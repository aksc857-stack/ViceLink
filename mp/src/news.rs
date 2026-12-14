// SPDX-License-Identifier: GPL-3.0-or-later
//! "What's new" in the Server Browser (0.20.0): `GET /news` on the server list's Worker, and
//! the built-in text from this version's CHANGELOG when that fails. Data only: the text is
//! cleaned and cut here, and the one picture is raw RGBA of an exact size (no image decoder).

use vicelink_mp_ui::NewsItem;

/// Biggest `/news` answer read (the Worker sends at most 5 short items).
pub const MAX_JSON_BYTES: usize = 16 * 1024;
/// The picture is exactly this many bytes (512 x 288 RGBA).
pub const IMAGE_BYTES: usize = (vicelink_mp_ui::icons::NEWS_IMAGE_W * vicelink_mp_ui::icons::NEWS_IMAGE_H * 4) as usize;
pub const MAX_ITEMS: usize = 5;
pub const MAX_TITLE: usize = 80;
pub const MAX_LINE: usize = 140;
pub const MAX_LINES: usize = 4;

/// A news answer, cleaned: each item with the id of its picture, if it has one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Feed {
    pub latest: String,
    pub items: Vec<(NewsItem, Option<String>)>,
}

/// Display text from the feed: no control, bidi or icon characters, at most `max` characters.
fn clean(raw: &str, max: usize) -> String {
    let no_icons: String = raw.chars().filter(|c| !('\u{E000}'..='\u{F8FF}').contains(c)).collect();
    crate::master::sanitize_display_text(&no_icons, max)
}

fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// Picture ids are short lower-case names (`[a-z0-9-]`, 1 to 32).
pub fn valid_image_id(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Reads a `/news` answer. Items that break a limit are left out, not cut.
pub fn parse(status: u32, body: &[u8]) -> Result<Feed, String> {
    if status != 200 {
        return Err(format!("the news server answered {status}"));
    }
    if body.len() > MAX_JSON_BYTES {
        return Err("the news answer is too big".to_owned());
    }
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| "the news answer is not valid".to_owned())?;
    let latest = v.get("version_latest").and_then(|l| l.as_str()).unwrap_or("");
    let latest = if latest.len() <= 16 && latest.bytes().all(|b| b.is_ascii_digit() || b == b'.') { latest.to_owned() } else { String::new() };
    let mut items = Vec::new();
    for it in v.get("items").and_then(|i| i.as_array()).map(Vec::as_slice).unwrap_or_default().iter().take(MAX_ITEMS) {
        let s = |k: &str| it.get(k).and_then(|x| x.as_str());
        let (Some(date), Some(title)) = (s("date"), s("title")) else { continue };
        let lines: Option<Vec<&str>> = it.get("lines").and_then(|l| l.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect());
        let lines = lines.unwrap_or_default();
        if !valid_date(date) || title.chars().count() > MAX_TITLE || lines.len() > MAX_LINES || lines.iter().any(|l| l.chars().count() > MAX_LINE) {
            continue;
        }
        let title = clean(title, MAX_TITLE);
        if title.is_empty() {
            continue;
        }
        let image = s("image").filter(|i| valid_image_id(i)).map(str::to_owned);
        let lines = lines.iter().map(|l| clean(l, MAX_LINE)).filter(|l| !l.is_empty()).collect();
        items.push((NewsItem { date: date.to_owned(), title, lines, image: None }, image));
    }
    Ok(Feed { latest, items })
}

/// What came with this version: the newest CHANGELOG section's bold lines, as one item.
pub fn builtin() -> Vec<NewsItem> {
    vec![from_changelog(include_str!("../../CHANGELOG.md"), vicelink_mp_proto::MP_VERSION)]
}

fn from_changelog(text: &str, version: &str) -> NewsItem {
    let section = text.split("\n## ").nth(1).unwrap_or("");
    let lines = section
        .lines()
        .filter_map(|l| l.trim().strip_prefix("- **"))
        .filter_map(|l| l.split_once("**").map(|(bold, _)| bold.trim_end_matches([':', '.', ' ']).to_owned()))
        .filter(|l| !l.is_empty())
        .take(6)
        .map(|l| clean(&l, MAX_LINE))
        .collect();
    NewsItem { date: "This version".into(), title: format!("Vice Link {version}"), lines, image: None }
}

/// `GET /news` (bounded: [`MAX_JSON_BYTES`], the list's HTTP timeout).
pub fn fetch(master_url: &str) -> Result<Feed, String> {
    let (status, body) = crate::master::get_capped(master_url, "/news", "application/json", MAX_JSON_BYTES)?;
    parse(status, &body)
}

/// `GET /news/image/<id>`: raw RGBA of exactly [`IMAGE_BYTES`], or an error.
pub fn fetch_image(master_url: &str, id: &str) -> Result<Vec<u8>, String> {
    if !valid_image_id(id) {
        return Err("bad picture id".to_owned());
    }
    let (status, body) = crate::master::get_capped(master_url, &format!("/news/image/{id}"), "application/octet-stream", IMAGE_BYTES)?;
    if status != 200 {
        return Err(format!("the news server answered {status}"));
    }
    if body.len() != IMAGE_BYTES {
        return Err(format!("the picture is {} bytes, not {IMAGE_BYTES}", body.len()));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_keeps_valid_items_and_cleans_text() {
        let body = br#"{"version_latest":"0.21.0","items":[
            {"date":"2026-12-14","title":"One\u0007 menu \ue001","lines":["a\u202e b","c"],"image":"n1"},
            {"date":"14 Dec","title":"bad date","lines":[]},
            {"date":"2026-12-01","title":"too many lines","lines":["1","2","3","4","5"]},
            {"date":"2026-12-02","title":"bad image id","lines":[],"image":"../x"}]}"#;
        let f = parse(200, body).unwrap();
        assert_eq!(f.latest, "0.21.0");
        assert_eq!(f.items.len(), 2);
        assert_eq!(f.items[0].0.title, "One menu");
        assert_eq!(f.items[0].0.lines, vec!["a b".to_owned(), "c".to_owned()]);
        assert_eq!(f.items[0].1.as_deref(), Some("n1"));
        assert_eq!(f.items[1].1, None, "a bad picture id is dropped, the item stays");
        assert!(parse(200, &vec![b' '; MAX_JSON_BYTES + 1]).is_err());
        assert!(parse(500, b"{}").is_err());
        assert!(parse(200, b"not json").is_err());
        let long = format!(r#"{{"items":[{{"date":"2026-12-14","title":"{}","lines":[]}}]}}"#, "x".repeat(MAX_TITLE + 1));
        assert!(parse(200, long.as_bytes()).unwrap().items.is_empty());
        assert_eq!(parse(200, br#"{"version_latest":"<b>","items":[]}"#).unwrap().latest, "");
    }

    #[test]
    fn builtin_news_comes_from_the_newest_changelog_section() {
        let text = "# Changelog\n\nintro\n\n## 0.9.0 (test)\n\n### Fixes\n- **Cars stay put.** More text.\n- plain line\n- **Chat works:** really\n\n## 0.8.0\n- **Old thing.**\n";
        let item = from_changelog(text, "0.9.0");
        assert_eq!(item.title, "Vice Link 0.9.0");
        assert_eq!(item.lines, vec!["Cars stay put".to_owned(), "Chat works".to_owned()]);
        let real = builtin();
        assert_eq!(real.len(), 1);
        assert!(!real[0].lines.is_empty(), "this version's CHANGELOG section has bold lines");
        assert!(real[0].lines.iter().all(|l| l.chars().count() <= MAX_LINE));
    }

    /// One HTTP answer per connection from a local socket, for each body in turn.
    fn serve(bodies: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let h = std::thread::spawn(move || {
            let mut paths = Vec::new();
            for body in bodies {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                paths.push(String::from_utf8_lossy(&req[..n]).split(' ').nth(1).unwrap_or("").to_owned());
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
            paths
        });
        (url, h)
    }

    #[test]
    fn fetches_are_capped_and_the_picture_must_be_exact() {
        let ok = br#"{"version_latest":"0.20.0","items":[{"date":"2026-12-14","title":"Hi","lines":[]}]}"#.to_vec();
        let (url, h) = serve(vec![ok, vec![b' '; MAX_JSON_BYTES + 10], vec![7; IMAGE_BYTES], vec![7; IMAGE_BYTES - 1], vec![7; IMAGE_BYTES + 1]]);
        assert_eq!(fetch(&url).unwrap().items.len(), 1);
        assert!(fetch(&url).is_err(), "over 16 KiB");
        assert_eq!(fetch_image(&url, "n1").unwrap().len(), IMAGE_BYTES);
        assert!(fetch_image(&url, "n1").unwrap_err().contains("not 589824"));
        assert!(fetch_image(&url, "n1").is_err(), "one byte too many");
        assert!(fetch_image(&url, "../x").is_err(), "no request for a bad id");
        assert_eq!(h.join().unwrap(), ["/news", "/news", "/news/image/n1", "/news/image/n1", "/news/image/n1"]);
    }

    #[test]
    fn picture_ids_are_plain_names() {
        assert!(valid_image_id("2026-12-14-a1"));
        assert!(!valid_image_id(""));
        assert!(!valid_image_id("A1"));
        assert!(!valid_image_id("a/b"));
        assert!(!valid_image_id(&"a".repeat(33)));
    }
}
