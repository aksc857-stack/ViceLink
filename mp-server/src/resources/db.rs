// SPDX-License-Identifier: GPL-3.0-or-later
//! A resource's own SQLite file (`data/db/<name>.db` next to `server.ini`), for SixM's `db.*`.
//! The guards are SixM's (apps/sixm-server/src/database/sql.rs): an authorizer that allows only
//! the resource's own tables, no ATTACH, no extensions, defensive mode, size limits and a time
//! limit for every request. Runs on the server thread: a request is short and bounded.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rusqlite::hooks::{AuthAction as Action, AuthContext, Authorization};
use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{Connection, OpenFlags};

/// SixM's defaults (`[database]` in its server.toml).
pub const MOST_ROWS: usize = 1000;
pub const MOST_SQL: usize = 16384;
pub const MOST_VALUES: usize = 250;
pub const MOST_STATEMENTS: usize = 64;
pub const RUN_MS: u64 = 2000;
pub const MOST_FILE_BYTES: u64 = 1 << 30;

/// One value in or out.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

/// A statement's bound values: `?` in order, or `@name` / `:name` / `$name`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Params {
    #[default]
    None,
    List(Vec<Cell>),
    Named(Vec<(String, Cell)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Run,
    All,
    One,
    Scalar,
    Insert,
}

pub type Row = Vec<(String, Cell)>;

#[derive(Debug, PartialEq)]
pub enum Answer {
    /// Rows changed.
    Count(usize),
    Rows(Vec<Row>),
    One(Option<Row>),
    Scalar(Cell),
    /// The new row's id (0 when none was made).
    Insert(i64),
}

fn authorize(context: AuthContext<'_>) -> Authorization {
    let allowed = match context.action {
        Action::Select | Action::Recursive => true,
        Action::Read { column_name: "", .. } if context.database_name.is_none() => true,
        Action::CreateTable { .. }
        | Action::DropTable { .. }
        | Action::CreateIndex { .. }
        | Action::DropIndex { .. }
        | Action::Insert { .. }
        | Action::Update { .. }
        | Action::Delete { .. }
        | Action::Read { .. }
        | Action::Reindex { .. } => {
            context.database_name == Some("main")
                || (context.database_name == Some("temp")
                    && matches!(context.action, Action::Read { table_name: "sqlite_temp_master", .. } | Action::Update { table_name: "sqlite_temp_master", .. }))
        }
        Action::AlterTable { database_name, .. } => database_name == "main",
        Action::Pragma { pragma_name, .. } => matches!(pragma_name.to_ascii_lowercase().as_str(), "table_info" | "index_list"),
        Action::Function { function_name } => !matches!(function_name.to_ascii_lowercase().as_str(), "load_extension" | "readfile" | "writefile" | "fts3_tokenizer"),
        _ => false,
    };
    if allowed { Authorization::Allow } else { Authorization::Deny }
}

fn err(e: rusqlite::Error) -> String {
    match e.sqlite_extended_error_code().map(|n| n & 255) {
        Some(11 | 26) => "database corrupt: keep the file and its -wal for the owner".into(),
        Some(13) => "database disk or size limit full".into(),
        Some(23) => "database action not permitted".into(),
        Some(9) => "database query took too long".into(),
        _ => match e {
            rusqlite::Error::SqlInputError { msg, .. } => msg,
            other => other.to_string(),
        }
        .chars()
        .take(240)
        .filter(|c| !c.is_control())
        .collect(),
    }
}

/// One resource's database, opened on its first use.
pub struct Db {
    path: PathBuf,
    conn: Option<Connection>,
}

impl Db {
    pub fn new(path: PathBuf) -> Db {
        Db { path, conn: None }
    }

    fn conn(&mut self) -> Result<&mut Connection, String> {
        if self.conn.is_none() {
            self.conn = Some(self.open()?);
        }
        Ok(self.conn.as_mut().expect("opened"))
    }

    fn open(&self) -> Result<Connection, String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot make the database folder: {e}"))?;
        }
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let p = PathBuf::from(format!("{}{suffix}", self.path.display()));
            if std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err("the database file is a link; refused".into());
            }
        }
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW)
            .map_err(|e| format!("database unavailable: {}", err(e)))?;
        db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true).map_err(err)?;
        db.busy_timeout(Duration::ZERO).map_err(err)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL").map_err(err)?;
        let page: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0)).map_err(err)?;
        let max = (MOST_FILE_BYTES / page.max(512) as u64) as i64;
        let _: i64 = db.query_row(&format!("PRAGMA max_page_count={max}"), [], |r| r.get(0)).map_err(err)?;
        use rusqlite::limits::Limit::*;
        db.set_limit(SQLITE_LIMIT_VARIABLE_NUMBER, MOST_VALUES as i32).map_err(err)?;
        db.set_limit(SQLITE_LIMIT_LENGTH, 1 << 20).map_err(err)?;
        db.set_limit(SQLITE_LIMIT_SQL_LENGTH, MOST_SQL as i32).map_err(err)?;
        db.set_limit(SQLITE_LIMIT_COLUMN, 128).map_err(err)?;
        db.set_limit(SQLITE_LIMIT_EXPR_DEPTH, 64).map_err(err)?;
        db.set_limit(SQLITE_LIMIT_ATTACHED, 0).map_err(err)?;
        Ok(db)
    }

    /// One statement, in a transaction of its own.
    pub fn exec(&mut self, kind: Kind, sql: &str, params: &Params) -> Result<Answer, String> {
        let mut answer = Answer::Count(0);
        self.transaction_of(&[(kind, sql.to_owned(), params.clone())], &mut answer)?;
        Ok(answer)
    }

    /// All the statements or none.
    pub fn transaction(&mut self, list: &[(String, Params)]) -> Result<(), String> {
        if list.len() > MOST_STATEMENTS {
            return Err(format!("more than {MOST_STATEMENTS} statements in one transaction"));
        }
        let list: Vec<_> = list.iter().map(|(s, p)| (Kind::Run, s.clone(), p.clone())).collect();
        self.transaction_of(&list, &mut Answer::Count(0))
    }

    fn transaction_of(&mut self, list: &[(Kind, String, Params)], answer: &mut Answer) -> Result<(), String> {
        for (_, sql, _) in list {
            if sql.len() > MOST_SQL {
                return Err(format!("a statement longer than {MOST_SQL} bytes"));
            }
        }
        let db = self.conn()?;
        db.execute_batch("BEGIN").map_err(err)?;
        let start = Instant::now();
        let run = Duration::from_millis(RUN_MS);
        let result = (|| {
            db.authorizer(Some(authorize)).map_err(err)?;
            db.progress_handler(500, Some(move || start.elapsed() >= run)).map_err(err)?;
            for (kind, sql, params) in list {
                *answer = one(db, *kind, sql, params).map_err(|e| format!("{e} [{}]", sql.chars().take(80).map(|c| if c.is_control() { ' ' } else { c }).collect::<String>()))?;
            }
            Ok(())
        })();
        let _ = db.progress_handler(0, None::<fn() -> bool>);
        let _ = db.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        match result {
            Ok(()) => db.execute_batch("COMMIT").map_err(|e| {
                let why = err(e);
                let _ = db.execute_batch("ROLLBACK");
                why
            }),
            Err(e) => {
                let _ = db.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }
}

fn bind(stmt: &mut rusqlite::Statement<'_>, params: &Params) -> Result<(), String> {
    let to_sql = |c: &Cell| match c {
        Cell::Null => Sql::Null,
        Cell::Int(i) => Sql::Integer(*i),
        Cell::Real(r) => Sql::Real(*r),
        Cell::Text(t) => Sql::Text(t.clone()),
    };
    match params {
        Params::None => {}
        Params::List(list) => {
            if list.len() > MOST_VALUES {
                return Err(format!("more than {MOST_VALUES} values"));
            }
            for (i, c) in list.iter().enumerate() {
                if i < stmt.parameter_count() {
                    stmt.raw_bind_parameter(i + 1, to_sql(c)).map_err(err)?;
                }
            }
        }
        Params::Named(list) => {
            for (name, c) in list {
                for prefix in ['@', ':', '$'] {
                    if let Some(i) = stmt.parameter_index(&format!("{prefix}{name}")).map_err(err)? {
                        stmt.raw_bind_parameter(i, to_sql(c)).map_err(err)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn one(db: &Connection, kind: Kind, sql: &str, params: &Params) -> Result<Answer, String> {
    let mut stmt = db.prepare(sql).map_err(err)?;
    if stmt.parameter_count() > MOST_VALUES {
        return Err(format!("more than {MOST_VALUES} values"));
    }
    bind(&mut stmt, params)?;
    if stmt.column_count() == 0 {
        let n = stmt.raw_execute().map_err(err)?;
        return Ok(match kind {
            Kind::Insert => Answer::Insert(if n > 0 { db.last_insert_rowid() } else { 0 }),
            Kind::All => Answer::Rows(Vec::new()),
            Kind::One => Answer::One(None),
            Kind::Scalar => Answer::Scalar(Cell::Null),
            Kind::Run => Answer::Count(n),
        });
    }
    let names: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    let mut rows = Vec::new();
    let mut q = stmt.raw_query();
    while let Some(r) = q.next().map_err(err)? {
        if rows.len() >= MOST_ROWS {
            return Err(format!("more than {MOST_ROWS} rows; add LIMIT"));
        }
        let mut row = Vec::with_capacity(names.len());
        for (i, n) in names.iter().enumerate() {
            let c = match r.get_ref(i).map_err(err)? {
                ValueRef::Null => Cell::Null,
                ValueRef::Integer(v) => Cell::Int(v),
                ValueRef::Real(v) => Cell::Real(v),
                ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).into_owned()),
                ValueRef::Blob(_) => return Err("blobs are not supported".into()),
            };
            row.push((n.clone(), c));
        }
        rows.push(row);
    }
    let first_one = |rows: Vec<Row>| -> Result<Option<Row>, String> {
        if rows.len() > 1 {
            return Err("more than one row".into());
        }
        Ok(rows.into_iter().next())
    };
    Ok(match kind {
        Kind::All | Kind::Run => Answer::Rows(rows),
        Kind::One => Answer::One(first_one(rows)?),
        Kind::Scalar => Answer::Scalar(first_one(rows)?.and_then(|r| r.into_iter().next()).map_or(Cell::Null, |(_, c)| c)),
        Kind::Insert => Answer::Insert(db.last_insert_rowid()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (Db, PathBuf) {
        let dir = std::env::temp_dir().join(format!("vl-res-db-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Db::new(dir.join("db").join("t.db")), dir)
    }

    #[test]
    fn statements_bind_and_answer() {
        let (mut d, dir) = db();
        d.exec(Kind::Run, "CREATE TABLE t(id INTEGER PRIMARY KEY, name TEXT)", &Params::None).unwrap();
        assert_eq!(d.exec(Kind::Insert, "INSERT INTO t(name) VALUES(?)", &Params::List(vec![Cell::Text("a".into())])).unwrap(), Answer::Insert(1));
        d.exec(Kind::Run, "INSERT INTO t(name) VALUES(@n)", &Params::Named(vec![("n".into(), Cell::Text("b".into()))])).unwrap();
        assert_eq!(d.exec(Kind::Scalar, "SELECT COUNT(*) FROM t", &Params::None).unwrap(), Answer::Scalar(Cell::Int(2)));
        assert!(matches!(d.exec(Kind::All, "SELECT name FROM t ORDER BY id", &Params::None).unwrap(), Answer::Rows(r) if r.len() == 2));
        assert!(d.exec(Kind::One, "SELECT name FROM t", &Params::None).is_err(), "two rows for one");
        assert!(d.transaction(&[("INSERT INTO t(name) VALUES('c')".into(), Params::None), ("INSERT INTO nope VALUES(1)".into(), Params::None)]).is_err());
        assert_eq!(d.exec(Kind::Scalar, "SELECT COUNT(*) FROM t", &Params::None).unwrap(), Answer::Scalar(Cell::Int(2)), "rolled back");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_sandbox_holds() {
        let (mut d, dir) = db();
        for bad in ["ATTACH DATABASE 'x.db' AS x", "PRAGMA writable_schema=ON", "SELECT load_extension('x')", "VACUUM INTO 'y.db'", "BEGIN"] {
            assert!(d.exec(Kind::Run, bad, &Params::None).is_err(), "{bad}");
        }
        assert!(!std::path::Path::new("x.db").exists() && !std::path::Path::new("y.db").exists());
        assert!(d.exec(Kind::Run, "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c) SELECT COUNT(*) FROM c", &Params::None).is_err(), "endless query stopped");
        let _ = std::fs::remove_dir_all(dir);
    }
}
