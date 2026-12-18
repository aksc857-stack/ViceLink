// SPDX-License-Identifier: GPL-3.0-or-later
//! GotTwoApples MP runtime orchestration:
//! - Init thread startup (paths, off-thread logger, `mp.ini`, `rvas.json`, HookHub, standalone
//!   Present host when `bin\dxgi.dll` is absent, input registration, title-base discovery).
//! - Present callback feeding `vicelink-mp-ui` with zero work when nothing is shown.
//! - 125 Hz input + UI loop + 5 s profiler flush.
//! - Clean unload unregistering all HookHub tokens, VEH, GPU resources, and background threads.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use vicelink_game::budget::FrameBudget;
use vicelink_game::mem::VehGuard;
use vicelink_game::rva::RvaTable;
use vicelink_hookhub::{
    HookHub, PRESENT_PRIORITY_MP_HUD, PresentCallbacks, PresentFrameCtx, PresentHostMode,
    PresentToken, StandaloneHostOptions, TickToken,
};
use vicelink_mp_proto::{MP_VERSION, PROTO_VERSION};
use vicelink_mp_ui::OverlayRenderer;
use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::config::MpConfig;
use crate::driver::{SessionDriver, SharedSessionBridge};
use crate::game_bridge::{
    GameTickContext, find_and_publish_title_base, install_veh, interruptible_sleep,
    register_main_tick,
};
use crate::host::{HostManager, HostStatusSnapshot};
use crate::input::{self, InputPoller, arm_close_latch, monotonic_ms, sync_suppression_flags};
use crate::logger::LogHandle;
use crate::menu::{AboutSnapshot, MenuSessionAction, MpMenuController};
use crate::net::{NetClient, NetConfig, ws_client::copy_to_clipboard};
use crate::paths::MpPaths;
use crate::pose::{PoseDebugConfig, PoseDebugRuntime};
use crate::profiler::MpProfiler;
use crate::session::{JoinTarget, parse_join_target};
use crate::sync::SyncRegistry;

/// Stored `HMODULE` saved during `DllMain(DLL_PROCESS_ATTACH)`.
pub static DLL_HMODULE: AtomicUsize = AtomicUsize::new(0);

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
static RENDERER: OnceLock<OverlayRenderer> = OnceLock::new();

/// What the news thread sends back (0.20.0).
enum NewsMsg {
    Feed(Result<crate::news::Feed, String>),
    /// The picture for feed number `.0` (raw RGBA of exactly `news::IMAGE_BYTES`).
    Image(u32, Result<Vec<u8>, String>),
}
static PROFILER: OnceLock<MpProfiler> = OnceLock::new();
static SESSION_BRIDGE: OnceLock<SharedSessionBridge> = OnceLock::new();
static RUNTIME: OnceLock<Mutex<RuntimeHandles>> = OnceLock::new();

fn renderer() -> &'static OverlayRenderer {
    RENDERER.get_or_init(OverlayRenderer::new)
}

fn profiler() -> &'static MpProfiler {
    PROFILER.get_or_init(|| MpProfiler::new(false))
}

fn session_bridge() -> &'static SharedSessionBridge {
    SESSION_BRIDGE.get_or_init(SharedSessionBridge::new)
}

struct RuntimeHandles {
    logger: Option<LogHandle>,
    tick_token: Option<TickToken>,
    /// Pause-safe tick (co-op holds, paused state); dropped with `tick_token`.
    pause_token: Option<TickToken>,
    tick_ctx: Option<Box<GameTickContext>>,
    pose_debug: Option<PoseDebugRuntime>,
    present_token: Option<PresentToken>,
    input_token: Option<vicelink_hookhub::InputToken>,
    veh_guard: Option<VehGuard>,
    base_scan_thread: Option<JoinHandle<()>>,
    ui_thread: Option<JoinHandle<()>>,
}

impl RuntimeHandles {
    fn empty() -> Self {
        Self {
            logger: None,
            tick_token: None,
            pause_token: None,
            tick_ctx: None,
            pose_debug: None,
            present_token: None,
            input_token: None,
            veh_guard: None,
            base_scan_thread: None,
            ui_thread: None,
        }
    }
}

/// The main log, when it can be had without waiting (for rare lines from deep code).
pub fn try_logger() -> Option<LogHandle> {
    handles().try_lock().ok().and_then(|g| g.logger.clone())
}

fn handles() -> &'static Mutex<RuntimeHandles> {
    RUNTIME.get_or_init(|| Mutex::new(RuntimeHandles::empty()))
}

// ---------------------------------------------------------------------------
// Present Callbacks (zero work when nothing is shown)
// ---------------------------------------------------------------------------

/// Frames any Present host dispatched to us (used to detect a loaded-but-silent menu proxy).
static PRESENT_FRAMES_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How long the game must be ticking with zero Present frames before MP takes over hosting.
const SILENT_PROXY_TAKEOVER_AFTER: Duration = Duration::from_secs(15);

unsafe extern "system" fn mp_present_on_frame(_user_data: usize) {
    PRESENT_FRAMES_SEEN.fetch_add(1, Ordering::Relaxed);
    let prof = profiler();
    if !prof.is_enabled() {
        return;
    }
    let logger_opt = handles()
        .try_lock()
        .ok()
        .and_then(|g| g.logger.clone());
    prof.record_present_frame(Instant::now(), logger_opt.as_ref());
}

unsafe extern "system" fn mp_present_record(ctx: *const PresentFrameCtx, _user_data: usize) -> u8 {
    let r = renderer();
    if !r.wants_draw_flag().load(Ordering::Acquire) || ctx.is_null() {
        return 0;
    }
    let ctx = unsafe { &*ctx };
    if ctx.cmd_list.is_null() || ctx.backbuffer.is_null() || ctx.width == 0 || ctx.height == 0 {
        return 0;
    }
    // The menu pointer moves every frame, not only on the UI loop's ~8 ms tick (it stepped).
    let (dx, dy) = vicelink_hookhub::input::take_menu_mouse_motion();
    vicelink_mp_ui::pointer_nudge(dx, dy, ctx.width, ctx.height);

    let prof = profiler();
    let t0 = prof.is_enabled().then(Instant::now);

    let drew = crate::safety::guard("overlay", || {
        // Borrow COM interfaces without taking ownership of the host's refcount.
        let cmd_list = unsafe {
            core::mem::ManuallyDrop::new(ID3D12GraphicsCommandList::from_raw(ctx.cmd_list))
        };
        let backbuffer = unsafe {
            core::mem::ManuallyDrop::new(ID3D12Resource::from_raw(ctx.backbuffer))
        };
        let fmt = DXGI_FORMAT(ctx.dxgi_format as i32);
        matches!(
            r.record_for_backbuffer(&cmd_list, &backbuffer, ctx.width, ctx.height, fmt),
            Ok(true)
        )
    })
    .unwrap_or(false);

    if let Some(start) = t0 {
        let us = start
            .elapsed()
            .as_micros()
            .min(u128::from(u32::MAX)) as u32;
        prof.record_overlay_us(us);
    }

    u8::from(drew)
}

unsafe extern "system" fn mp_present_on_resize(_swapchain: *mut c_void, _user_data: usize) {
    renderer().on_resize();
}

// ---------------------------------------------------------------------------
// Init Thread Entry (spawned from DllMain, runs strictly outside loader lock)
// ---------------------------------------------------------------------------

/// Entry point for the single Win32 init thread spawned by `DllMain`.
pub extern "system" fn init_thread_entry(_param: *mut c_void) -> u32 {
    let _ = std::panic::catch_unwind(init_main);
    0
}

fn describe_hookhub_owner(hub: &HookHub, our_mode: Option<PresentHostMode>) -> String {
    let ph = &hub.shared().present;
    let claimed = ph.host_claimed.load(Ordering::Acquire) != 0;
    let is_proxy = ph.host_is_dxgi_proxy.load(Ordering::Acquire) != 0;
    if claimed {
        if is_proxy {
            "bin\\dxgi.dll (Our Menu)".into()
        } else {
            "ViceLink (Standalone)".into()
        }
    } else if matches!(our_mode, Some(PresentHostMode::DeferredToDxgiProxy)) {
        "Waiting for bin\\dxgi.dll".into()
    } else {
        "Pending".into()
    }
}

fn old_dll_loaded() -> bool {
    #[cfg(windows)]
    {
        let name: Vec<u16> = crate::paths::OLD_DLL_NAME.encode_utf16().chain(Some(0)).collect();
        // SAFETY: NUL-terminated name; only checks whether the module is mapped.
        !unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name.as_ptr()) }.is_null()
    }
    #[cfg(not(windows))]
    false
}

fn init_main() {
    if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        return;
    }

    // 1. Resolve paths from HMODULE (`GetModuleFileNameW`).
    let hmod = DLL_HMODULE.load(Ordering::Acquire);
    let paths = match MpPaths::resolve_from_hmodule(hmod) {
        Some(p) => p,
        None => return,
    };
    let _ = paths.ensure_data_dir();
    let migrated = crate::paths::migrate_old_install(&paths);

    // 2. Start off-thread bounded log writer (`ViceLink.log` + `profile.log`).
    let logger = LogHandle::start(paths.log_path.clone(), paths.profile_path.clone());
    if let Ok(mut g) = handles().lock() {
        g.logger = Some(logger.clone());
    }
    crate::logger::install_panic_hook(logger.clone());
    crate::diag::install(&logger);
    if crate::crash_log::install(&paths.log_path) {
        logger.info("[crash-log] on (writes only for an unhandled exception, or a recent fault at exit marked as maybe handled)".to_string());
    }
    logger.important(format!(
        "Vice Link {MP_VERSION} (build {}, proto v{PROTO_VERSION}) starting",
        vicelink_diag::BUILD
    ));
    logger.info(format!("DLL path: {}", paths.display_load_path()));
    logger.info(format!("Data dir: {}", paths.data_dir.display()));
    logger.info(format!("[pose] {} learned rigs loaded from the last games", crate::pose::frame::load_rigs(&paths.data_dir)));
    for line in &migrated {
        logger.info(line.clone());
    }
    // The old DLL already running in this process: two copies would fight over the same hooks.
    if old_dll_loaded() {
        logger.important(format!(
            "[{}] [migrate] {} is also loaded this session; Vice Link stays off until the game is restarted once",
            vicelink_diag::codes::INIT_OLD_DLL,
            crate::paths::OLD_DLL_NAME
        ));
        return;
    }
    if let Some(root) = &paths.larp_root {
        logger.info(format!("Detected LarpRoot: {}", root.display()));
    }

    // 2a. Player profile (the MP character).
    crate::free_tools::init(&paths.data_dir);
    for step in crate::crash_guard::init(&paths.data_dir, vicelink_mp_proto::MP_VERSION) {
        crate::toasts::push(crate::toasts::ToastKind::Warn, crate::crash_guard::NOTICE, std::time::Instant::now());
        logger.warn(format!("[safety] '{step}' is off after the last crash"));
    }
    crate::wallet::init(&paths.data_dir);
    let prof = crate::profile::init(&paths.data_dir);
    match &prof.character {
        Some(c) => logger.info(format!("[profile] character {:#018x} look {:#010x} '{}', {} saved", c.model, c.outfit, c.name, prof.saved.len())),
        None => logger.info("[profile] no character chosen yet: the picker opens on the first connect".to_string()),
    }

    // 2b. Icons (`ViceLink\icons.rgba`): built here at first run from the player's own game files.
    let icons_path = paths.data_dir.join("icons.rgba");
    let bytes = crate::game_icons::load_or_build(&paths.data_dir, paths.larp_root.as_deref(), &mut |warn, line| {
        if warn { logger.warn(line) } else { logger.info(line) }
    });
    let icons = match bytes.as_deref().map(vicelink_mp_ui::icons::IconAtlas::parse) {
        Some(Some(a)) => {
            logger.info(format!("[ui] icons loaded: {} ({} icons, {}x{})", icons_path.display(), a.keys.len(), a.width, a.height));
            Some(a)
        }
        Some(None) => {
            logger.warn(format!("[ui] icons file {} is not valid: kill feed shows names only", icons_path.display()));
            None
        }
        None => {
            logger.info("[ui] no icons: kill feed shows names only".to_string());
            None
        }
    };
    // The Vice Link menu banner is built in; it shares the icon texture.
    // The news picture's place is kept blank from the start (filled when one is fetched).
    let atlas = vicelink_mp_ui::icons::IconAtlas::with_banner(icons);
    // Menu header pictures (0.24.0), from the player's own game files like the icons.
    let atlas = match crate::game_icons::load_or_build_menu_art(&paths.data_dir, paths.larp_root.as_deref(), &mut |warn, line| {
        if warn { logger.warn(line) } else { logger.info(line) }
    }) {
        Some(bytes) => {
            let before = atlas.keys.len();
            let atlas = atlas.with_menu_art(&bytes);
            match atlas.keys.len() - before {
                0 => logger.warn("[ui] menuart.rgba is not valid: menu headers show the logo on night".to_string()),
                n => logger.info(format!("[ui] menu pictures loaded: {n}")),
            }
            atlas
        }
        None => {
            logger.info("[ui] no menu pictures: menu headers show the logo on night".to_string());
            atlas
        }
    };
    let blank = vec![0u8; crate::news::IMAGE_BYTES];
    let blank_logos = vec![0u8; (vicelink_mp_ui::icons::LOGO_SHEET_W * vicelink_mp_ui::icons::LOGO_SHEET_H * 4) as usize];
    let atlas = atlas.with_logo_sheet(&blank_logos).expect("blank logo sheet has its exact size");
    let blank_avatars = vec![0u8; (vicelink_mp_ui::icons::AVATAR_SHEET_W * vicelink_mp_ui::icons::AVATAR_SHEET_H * 4) as usize];
    let atlas = atlas.with_avatar_sheet(&blank_avatars).expect("blank picture sheet has its exact size");
    vicelink_mp_ui::icons::set_icon_atlas(atlas.with_news_image(&blank).expect("blank news picture has its exact size"));

    // 3. Load or create `mp.ini`.
    let (config, created_ini) = MpConfig::load_or_create(&paths.ini_path);
    logger.info(format!(
        "Config {} ({}): player='{}', menu_key=0x{:02X}, pad_combo={}, show_hud={}, profile={}, language={}",
        if created_ini { "created" } else { "loaded" },
        paths.ini_path.display(),
        config.player_name,
        config.menu_key,
        config.pad_combo.as_ini_str(),
        config.show_hud,
        config.profile,
        if config.arabic { "ar" } else { "en" },
    ));

    // Start header: versions, launcher, mods folder, machine and the full settings (secrets hidden).
    logger.important(crate::diag::start_header(&paths, &config));

    if let Some(note) = crate::account::load(&paths.data_dir) {
        logger.warn(note);
    }
    crate::stats::init(&paths.data_dir, Some(logger.clone()));
    crate::history::init(&paths.data_dir);
    crate::story_saves::init(&paths.data_dir, paths.larp_root.as_deref());
    crate::sound::set_invite_choice(config.invite_sound);
    if let Some(name) = crate::account::status().name {
        logger.info(format!("[account] signed in as {name}"));
    }

    // Configure profiler enabled state from `mp.ini`.
    profiler().set_enabled(config.profile);
    crate::profiler::register_active_profiler(profiler());

    // 4. Load `rvas.json` via `vicelink-game`'s canonical lookup order.
    let rvas = RvaTable::load_with_dirs(Some(&paths.dll_dir), paths.larp_root.as_deref());
    if rvas.loaded {
        logger.important(format!(
            "Loaded rvas.json ({} keys) from {}",
            rvas.populated_count(),
            rvas.source_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| rvas.source_label.clone())
        ));
    } else {
        logger.warn(format!(
            "[{}] rvas.json not found (searched: {:?}); player position / main_tick hook unavailable",
            vicelink_diag::codes::INIT_RVAS,
            RvaTable::candidate_paths(Some(&paths.dll_dir), paths.larp_root.as_deref())
        ));
    }

    // 5. Attach to HookHub.
    let hub = match HookHub::attach_or_create() {
        Ok(h) => h,
        Err(e) => {
            logger.error(format!("[{}] HookHub::attach_or_create failed: {e}", vicelink_diag::codes::INIT_HOOKHUB));
            return;
        }
    };
    let our_menu_detected = HookHub::our_dxgi_proxy_present();
    logger.important(format!(
        "Attached to HookHub (our menu dxgi.dll detected: {our_menu_detected})"
    ));

    // 6. Start standalone Present host when `bin\dxgi.dll` is absent.
    let host_mode = if our_menu_detected {
        logger.info("Our menu (bin\\dxgi.dll) present — deferring Present hosting to dxgi.dll");
        Some(PresentHostMode::DeferredToDxgiProxy)
    } else {
        match hub.ensure_present_host(StandaloneHostOptions::default()) {
            Ok(mode) => {
                logger.important(format!("Standalone Present host mode: {mode:?}"));
                Some(mode)
            }
            Err(e) => {
                logger.error(format!("Failed to start standalone Present host: {e}"));
                None
            }
        }
    };

    // 7. Register Present subscriber (`wants_draw` guarantees 0.000 ms when idle).
    let r = renderer();
    match hub.register_present(PresentCallbacks {
        priority: PRESENT_PRIORITY_MP_HUD,
        wants_draw: r.wants_draw_flag() as *const _,
        on_frame: Some(mp_present_on_frame),
        record: mp_present_record,
        on_resize: Some(mp_present_on_resize),
        user_data: 0,
    }) {
        Ok(tok) => {
            if let Ok(mut g) = handles().lock() {
                g.present_token = Some(tok);
            }
            logger.info("Registered HookHub Present subscriber (PRESENT_PRIORITY_MP_HUD)");
        }
        Err(e) => {
            logger.error(format!("HookHub::register_present failed: {e}"));
        }
    }

    // 8. Register input filter with HookHub (keyboard, XInput, LarpCity pad page).
    match input::register_with_hookhub(hub, config.menu_key, config.pad_combo) {
        Ok(tok) => {
            if let Ok(mut g) = handles().lock() {
                g.input_token = Some(tok);
            }
            logger.info("Registered HookHub input filter and host IAT hooks");
        }
        Err(e) => {
            logger.error(format!("HookHub::register_input_filter failed: {e}"));
        }
    }

    // 9. Install VEH guard and spawn background title-base discovery + MainTick registration.
    if rvas.loaded {
        let veh = install_veh();
        if let Ok(mut g) = handles().lock() {
            g.veh_guard = veh;
        }
        let rvas_scan = rvas.clone();
        let log_scan = logger.clone();
        let pose_cfg = PoseDebugConfig::from_mp_config(&config);
        let scan_thread = std::thread::Builder::new()
            .name("mp-base-scan".into())
            .spawn(move || run_base_scan_and_hook(hub, rvas_scan, pose_cfg, log_scan))
            .ok();
        if let Ok(mut g) = handles().lock() {
            g.base_scan_thread = scan_thread;
        }
    }

    // 10. Start 125 Hz input/UI/profiler loop.
    let initial_about = AboutSnapshot {
        load_path: paths.display_load_path(),
        our_menu_detected,
        hookhub_owner: describe_hookhub_owner(hub, host_mode),
        player_pos: None,
    };
    let ui_paths = paths.clone();
    let ui_logger = logger.clone();
    let ui_thread = std::thread::Builder::new()
        .name("mp-ui-input".into())
        .spawn(move || {
            // Safety valve (0.25.0): a panic in the menu loop restarts it (the session ends with
            // it) instead of leaving a frozen menu; bounded, then it stays down with a reason.
            for attempt in 1..=UI_LOOP_RESTARTS {
                let (c, a, p, l) = (config.clone(), initial_about.clone(), ui_paths.clone(), ui_logger.clone());
                if crate::safety::guard("menu", || run_ui_input_loop(hub, c, a, host_mode, p, l)).is_some() {
                    break;
                }
                if attempt == UI_LOOP_RESTARTS {
                    ui_logger.error(format!("[safety] menu: failed {UI_LOOP_RESTARTS} times; the menu stays off until the game restarts. Send ViceLink.log to fix"));
                } else {
                    ui_logger.error(format!("[safety] menu: restarted after an error ({attempt}/{UI_LOOP_RESTARTS})"));
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        })
        .ok();
    if let Ok(mut g) = handles().lock() {
        g.ui_thread = ui_thread;
    }
}

fn run_base_scan_and_hook(
    hub: &'static HookHub,
    rvas: RvaTable,
    pose_cfg: PoseDebugConfig,
    logger: LogHandle,
) {
    // Poll for `game_scarlett_master.exe` up to 120 s (larp::mods runs before the title maps).
    let start = Instant::now();
    let max_wait = Duration::from_secs(120);
    let mut attempt = 0u32;

    while !SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        attempt += 1;
        if let Some(base) = find_and_publish_title_base(hub, &rvas) {
            logger.important(format!(
                "Resolved title_image_base = 0x{base:X} on attempt {attempt} ({:.1}s)",
                start.elapsed().as_secs_f32()
            ));
            logger.important(crate::diag::game_build_line(base));

            // Register deferred HookHub context so `skin_mtx_*` hooks install lazily ONLY when
            // `[debug]` flags are on OR when the first pose-driven remote player copy appears.
            crate::pose::register_pose_hook_context(hub, base, rvas.clone(), logger.clone());

            // Phase 0/1 pose debug prototype: ONLY installs skin_mtx_* hooks & MainTick callback
            // when `[debug] skeleton_probe = true` or `[debug] mirror_ped = true` (default OFF).
            let pose_rt = if pose_cfg.any_enabled() {
                PoseDebugRuntime::try_start_shared(
                    hub,
                    base,
                    rvas.clone(),
                    &pose_cfg,
                    profiler(),
                    logger.clone(),
                )
            } else {
                None
            };

            let ctx = Box::new(GameTickContext::new(
                base,
                rvas,
                profiler(),
                session_bridge(),
                Some(logger.clone()),
            ));
            let reg_res = register_main_tick(hub, &ctx);
            match reg_res {
                Ok(tok) => {
                    let pause = match crate::game_bridge::register_pause_tick(hub, &ctx) {
                        Some(Ok(t)) => {
                            logger.important("Registered HookHub PauseSafeTick callback (co-op holds, paused state)");
                            Some(t)
                        }
                        Some(Err(e)) => {
                            logger.warn(format!("PauseSafeTick not registered: {e:?} (paused players vanish after 8 s, no co-op cutscene holds)"));
                            None
                        }
                        None => None,
                    };
                    crate::coop::set_pause_tick_ready(pause.is_some());
                    if let Ok(mut g) = handles().lock() {
                        g.pause_token = pause;
                        g.tick_ctx = Some(ctx);
                        g.tick_token = Some(tok);
                        g.pose_debug = pose_rt;
                    }
                    session_bridge().set_main_tick_active(true);
                    logger.important("Registered HookHub MainTick callback (PRIORITY_MP = 200)");
                    crate::diag::start_watcher();
                }
                Err(e) => {
                    if let Ok(mut g) = handles().lock() {
                        g.pose_debug = pose_rt;
                    }
                    logger.error(format!("[{}] HookHub::register_callsite(MainTick) failed: {e}", vicelink_diag::codes::INIT_MAIN_TICK));
                }
            }
            return;
        }

        if start.elapsed() >= max_wait {
            logger.warn(format!("[{}] Timed out after 120s waiting for game_scarlett_master.exe image base", vicelink_diag::codes::INIT_TITLE_BASE));
            return;
        }
        let delay = if attempt <= 20 {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(500)
        };
        if !interruptible_sleep(delay, &SHUTDOWN_REQUESTED) {
            return;
        }
    }
}

fn read_latest_player_pos() -> Option<[f32; 3]> {
    handles()
        .try_lock()
        .ok()
        .and_then(|g| g.tick_ctx.as_ref().and_then(|ctx| ctx.pos.load()))
}

/// How often the menu loop is started again after a panic.
const UI_LOOP_RESTARTS: u32 = 3;

fn run_ui_input_loop(
    hub: &'static HookHub,
    config: MpConfig,
    initial_about: AboutSnapshot,
    mut host_mode: Option<PresentHostMode>,
    paths: MpPaths,
    logger: LogHandle,
) {
    let mut ctrl = MpMenuController::new(config, initial_about.clone());
    let mut poller = InputPoller::new();
    let r = renderer();
    r.sync_state(&ctrl.ui);

    let load_path = initial_about.load_path;
    let our_menu_detected = initial_about.our_menu_detected;
    let mut last_about_refresh = Instant::now() - Duration::from_secs(1);

    let mut host_mgr = HostManager::new();
    let mut active_net: Option<NetClient> = None;
    let mut host_error: Option<String> = None;
    let (browser_tx, browser_rx) =
        std::sync::mpsc::channel::<(u64, Result<Vec<crate::master::ListedServer>, String>)>();
    let mut browser_fetch_seq: u64 = 0;
    // News (0.20.0): the feed, then its picture, from one bounded thread at a time.
    let (news_tx, news_rx) = std::sync::mpsc::channel::<NewsMsg>();
    let mut news_in_flight = false;
    // Picture handed to the renderer: (feed number, generation); shown once the GPU has it.
    let mut news_upload: Option<(u32, u32)> = None;
    // Server logos (0.24.0): one thread at a time fetches a round (at most
    // `server_logos::MAX_FETCH`, one after another); `None` ends the round.
    type LogoMsg = Option<(String, Result<Vec<vicelink_icons::logo::Frame>, String>)>;
    let (logo_tx, logo_rx) = std::sync::mpsc::channel::<LogoMsg>();
    let mut logo_in_flight = false;
    let mut news_gen: u32 = 0;
    // Server Browser pings (0.20.0): answers by round, and the switch that stops an older round.
    let (ping_tx, ping_rx) = std::sync::mpsc::channel::<(u32, usize, crate::net::probe::Answer)>();
    let mut ping_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>> = None;
    // "On my network": one broadcast at a time (bounded in `net::probe::lan_scan`).
    type LanFound = Result<Vec<(std::net::SocketAddr, crate::net::probe::Ping, vicelink_mp_proto::InfoResponse)>, String>;
    let (lan_tx, lan_rx) = std::sync::mpsc::channel::<LanFound>();
    let mut lan_in_flight = false;
    // `/auth <ticket>` lines from the ticket thread, and whether this session already got one.
    let (auth_tx, auth_rx) = std::sync::mpsc::channel::<String>();
    // Token the ticket was asked with in this session (a new sign-in asks again).
    let mut auth_requested: Option<String> = None;
    // Talking / who is heard, as last drawn.
    let mut voice_shown: (bool, Vec<u16>) = (false, Vec::new());
    let mut voice_started = false;
    let (mut voice_open, mut voice_key_was_down) = (false, false);
    // Duel answer keys and the interact key (0.7.0): edge-triggered like the chat key.
    let (mut accept_was, mut decline_was, mut interact_was) = (false, false, false);
    // Which 1v1 keys the game is kept from (interact, accept, decline).
    let mut duel_blocked = [false; 3];
    // 0.21.0: the [G] hint comes and goes with every look at a player (286 lines in one session).
    let mut duel_key_log = [crate::logger::LineThrottle::default(); 3];
    let mut aimed_shown: Option<u16> = None;
    let mut browser_fetch_in_flight = false;
    let empty_rvas = RvaTable::default();
    let mut headless_driver = SessionDriver::new(
        SyncRegistry::with_defaults(Some(logger.clone())),
        Some(logger.clone()),
    );
    headless_driver.register_profiler_sections(profiler());

    let bridge = session_bridge();

    // Poll at ~125 Hz (8 ms) for responsive toggle, key repeat, and larp_hold heartbeat.
    let poll_interval = Duration::from_millis(8);

    // Silent-proxy watchdog: our menu's dxgi.dll can be loaded yet never see the swapchain
    // (e.g. VODKA routes it through Streamline). Then nothing draws and the window is never
    // subclassed, so the MP menu looks dead. Take over Present hosting ourselves.
    let mut silent_proxy_since: Option<Instant> = None;
    // Also when we patched the host's dxgi imports ourselves: a frame generator that makes its
    // own swapchain (through its own dxgi import) never passes through them, so no frame reaches
    // the menu and it looks dead while everything else runs.
    let mut silent_proxy_checked = !matches!(
        host_mode,
        Some(PresentHostMode::DeferredToDxgiProxy | PresentHostMode::StandaloneIatInstalled { .. })
    );
    let mut first_frame_logged = false;
    let mut menu_was_open = false;
    let mut chat_key_was_down = false;
    let mut console_key_was_down = false;
    // PgUp, PgDn, Tab on the console's terminal (edges; the menu input has no such keys).
    let mut term_keys_were_down = [false; 3];
    let mut overlays_were_animating = false;
    let mut phone_published: Option<Instant> = None;
    let mut phone_live = false;
    let mut phone_key_was = false;
    let mut seat_key_was = false;
    let mut anim_timer = AnimTimer::default();
    let mut key_capture = input::KeyCapture::default();

    while !SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        let now = Instant::now();
        let now_ms = monotonic_ms();

        if !first_frame_logged && PRESENT_FRAMES_SEEN.load(Ordering::Relaxed) > 0 {
            first_frame_logged = true;
            logger.important("[ui] the game's frames reach the menu: it can draw");
        }
        let menu_open = ctrl.ui.menu.is_open();
        if menu_open != menu_was_open {
            menu_was_open = menu_open;
            logger.info(format!(
                "[ui] menu {} (frames drawn so far: {})",
                if menu_open { "opened" } else { "closed" },
                PRESENT_FRAMES_SEEN.load(Ordering::Relaxed)
            ));
        }

        if !silent_proxy_checked {
            if PRESENT_FRAMES_SEEN.load(Ordering::Relaxed) > 0 {
                silent_proxy_checked = true;
            } else if bridge.is_main_tick_active() {
                let since = *silent_proxy_since.get_or_insert(now);
                if now.duration_since(since) >= SILENT_PROXY_TAKEOVER_AFTER {
                    silent_proxy_checked = true;
                    let captured = vicelink_hookhub::present_host::swapchain_captured();
                    logger.warn(format!(
                        "[ui] no game frame reached the menu in {}s of gameplay (mode {host_mode:?}, swapchain caught: {captured}): hooking the system dxgi Present directly",
                        SILENT_PROXY_TAKEOVER_AFTER.as_secs()
                    ));
                    match vicelink_hookhub::present_host::take_over_from_silent_dxgi_proxy() {
                        Ok(false) => logger.warn(
                            "[ui] the swapchain was caught but sends no frames: the menu cannot draw yet (send this log)",
                        ),
                        Ok(true) => {
                            logger.important(
                                "[ui] now hooked on the system dxgi Present: the menu should draw from the next frame".to_string()
                            );
                            host_mode = Some(PresentHostMode::StandaloneLateFallbackInstalled);
                        }
                        Err(e) => logger.error(format!(
                            "[ui] hooking the system dxgi Present failed: {e}; the menu cannot draw. If there is a bin\\dxgi.dll in the game folder, remove it."
                        )),
                    }
                }
            }
        }

        // Keep HookHub's shared LarpCity pad-hold heartbeat & 1500 ms release latch ticking.
        let _ = hub.tick_shared_larp_hold(now_ms);
        poller.ensure_wndproc_subclassed(hub);

        // Chat key (default ]): opens the chat box while connected and the menu is closed.
        let chat_key = ctrl.config.chat_key;
        let chat_key_down = chat_key != 0
            && !ctrl.ui.menu.is_open()
            && crate::input::foreground_is_our_process()
            && crate::input::key_down(chat_key as i32);
        if chat_key_down && !chat_key_was_down && ctrl.open_chat() {
            poller.clear_typing_state();
        }
        chat_key_was_down = chat_key_down;

        // Console key (0.20.0, default the key left of 1) or F1: drops the console, or closes it.
        let console_down = ctrl.session_connected()
            && !ctrl.ui.is_typing_text()
            && crate::input::foreground_is_our_process()
            && [ctrl.config.console_key, 0x70].iter().any(|&vk| vk != 0 && crate::input::key_down(vk as i32));
        if console_down && !console_key_was_down && ctrl.open_console() {
            poller.clear_typing_state();
        }
        console_key_was_down = console_down;
        if ctrl.console_terminal_shown() && crate::input::foreground_is_our_process() {
            for (i, vk) in [0x21, 0x22, 0x09].into_iter().enumerate() {
                let down = crate::input::key_down(vk);
                if down && !term_keys_were_down[i] {
                    match vk {
                        0x21 => ctrl.console_scroll(10),
                        0x22 => ctrl.console_scroll(-10),
                        _ => ctrl.console_complete(),
                    }
                }
                term_keys_were_down[i] = down;
            }
        } else {
            term_keys_were_down = [false; 3];
        }

        // Scoreboard while its key is held (0.5.0); notifications and the death screen animate.
        let sb_key = ctrl.config.scoreboard_key;
        let sb_held = sb_key != 0
            && ctrl.session_connected()
            && !ctrl.ui.menu.is_open()
            && !ctrl.ui.is_typing_text()
            && crate::input::foreground_is_our_process()
            && crate::input::key_down(sb_key as i32);
        ctrl.set_scoreboard_held(sb_held);
        // Push-to-talk (0.5.0): same rules as the scoreboard key.
        let vk = ctrl.config.voice_key;
        let can_talk = vk != 0 && ctrl.config.voice && ctrl.session_connected();
        let vk_down = can_talk
            && !ctrl.ui.is_typing_text()
            && crate::input::foreground_is_our_process()
            && crate::input::key_down(vk as i32);
        let talk = if ctrl.config.voice_toggle {
            // Open mic: each press flips it; leaving the session turns it off.
            if vk_down && !voice_key_was_down {
                voice_open = !voice_open;
            }
            voice_open &= can_talk;
            voice_open
        } else {
            voice_open = false;
            vk_down
        };
        voice_key_was_down = vk_down;
        // On an answered phone call the mic is open without the talk key (2026-12-18).
        let on_call = ctrl.config.voice && ctrl.session_connected() && crate::calls::talking_now();
        crate::voice::set_talking(talk || on_call);
        crate::calls::tick(std::time::Instant::now());
        if ctrl.config.voice && !voice_started && ctrl.session_connected() {
            voice_started = true;
            let log = logger.clone();
            crate::voice::start(move |m| log.info(m));
        }
        let voice_now = (crate::voice::talking(), crate::voice::speaking(Instant::now()));
        if voice_now != voice_shown {
            voice_shown = voice_now;
            ctrl.refresh_hud();
        }
        ctrl.hud_clock_tick();
        // 1v1 (0.7.0): answer an invite with its keys; the interact key opens the aimed player's page.
        let free_keys = ctrl.session_connected()
            && !ctrl.ui.menu.is_open()
            && !ctrl.ui.is_typing_text()
            && crate::input::foreground_is_our_process();
        let pressed = |vk: u32, was: &mut bool| {
            let down = vk != 0 && free_keys && crate::input::key_down(vk as i32);
            let edge = down && !*was;
            *was = down;
            edge
        };
        let now_duel = Instant::now();
        let mut duel_cmd: Option<String> = None;
        for (accept, hit) in [
            (true, pressed(ctrl.config.duel_accept_key, &mut accept_was)),
            (false, pressed(ctrl.config.duel_decline_key, &mut decline_was)),
        ] {
            if hit && duel_cmd.is_none() && crate::duel::pending_answer(now_duel) {
                match crate::duel::answer(accept, crate::profile::has_character(), now_duel) {
                    Ok(cmd) => {
                        // The same keys answer a teleport request when no duel invite is up (0.20.0
                        // log: a teleport `/accept` was logged as a duel answer).
                        let what = if cmd.starts_with("/duel") { "[duel] answered the 1v1 invite" } else { "[teleport] answered the teleport request" };
                        logger.info(format!("{what}: {cmd}"));
                        duel_cmd = Some(cmd.to_owned());
                    }
                    Err(why) => crate::toasts::push(crate::toasts::ToastKind::Warn, why, now_duel),
                }
            } else if hit && duel_cmd.is_none() && crate::tdm::pending_answer(now_duel) {
                // An open Team Deathmatch: accept joins, decline passes (0.25.0).
                match crate::tdm::answer(accept, crate::profile::has_character(), now_duel) {
                    Ok(Some(cmd)) => {
                        logger.info(format!("[tdm] answered with the keys: {cmd}"));
                        duel_cmd = Some(cmd);
                    }
                    Ok(None) => logger.info("[tdm] passed on the open match"),
                    Err(why) => crate::toasts::push(crate::toasts::ToastKind::Warn, why, now_duel),
                }
            } else if hit && duel_cmd.is_none() && crate::race::pending_answer(now_duel) {
                // No 1v1 or teleport waiting: the same keys answer a race invitation or open race.
                match crate::race::answer(accept, now_duel) {
                    Some(cmd) => {
                        logger.info(format!("[race] answered with the keys: {cmd}"));
                        duel_cmd = Some(cmd);
                    }
                    None => logger.info("[race] passed on the open race (not now)"),
                }
            }
        }
        if pressed(ctrl.config.seat_key, &mut seat_key_was) {
            crate::sync::vehicles::seat_cycle::ask();
        }
        if pressed(ctrl.config.interact_key, &mut interact_was)
            && let Some(id) = crate::sync::markers::aimed_player()
            && ctrl.open_player_page(id)
        {
            logger.info(format!("[menu] opened the page of the aimed player (id={id})"));
        }
        let aimed_now = crate::sync::markers::aimed_player();
        // While a key means something to us (the [G] hint, an invite) the game doesn't get it; once
        // blocked it stays blocked until let go, so the game never sees half a press.
        {
            let keys = [ctrl.config.interact_key, ctrl.config.duel_accept_key, ctrl.config.duel_decline_key];
            let inviting = free_keys && (crate::duel::pending_answer(now_duel) || crate::race::pending_answer(now_duel) || crate::tdm::pending_answer(now_duel));
            let want = [free_keys && aimed_now.is_some(), inviting, inviting];
            let mut vks = [0u32; 3];
            for i in 0..3 {
                let was = duel_blocked[i];
                duel_blocked[i] = keys[i] != 0 && (want[i] || (duel_blocked[i] && crate::input::key_down(keys[i] as i32)));
                if was != duel_blocked[i]
                    && let Some(skipped) = duel_key_log[i].pass(Instant::now(), Duration::from_secs(60))
                {
                    let since = if skipped > 0 { format!(" ({skipped} changes not logged in the last minute)") } else { String::new() };
                    logger.info(format!(
                        "[keys] {} key {:#04x} {}{since}",
                        ["player (G)", "accept 1v1 or teleport (Y)", "decline 1v1 or teleport (X)"][i],
                        keys[i],
                        if duel_blocked[i] { "kept from the game" } else { "back to the game" }
                    ));
                }
                if duel_blocked[i] {
                    vks[i] = keys[i];
                }
            }
            crate::input::set_duel_key_block(vks);
        }
        if aimed_now != aimed_shown {
            aimed_shown = aimed_now;
            ctrl.refresh_hud();
        }

        // One more redraw after the last one ends, so it leaves the screen.
        let animating = crate::phone::apps::animating(now_duel) || crate::toasts::animating() || crate::duel::animating(now_duel) || crate::race::animating(now_duel) || crate::tdm::animating(now_duel);
        if animating || overlays_were_animating {
            ctrl.refresh_hud();
        }
        overlays_were_animating = animating;
        if let Some(line) = anim_timer.step(animating, Instant::now()) {
            logger.info(line);
        }

        let typing = ctrl.ui.is_typing_text();
        let mut fx = if ctrl.is_binding() {
            match key_capture.poll() {
                Some(input::BindPress::Key(vk)) => ctrl.finish_binding(Some(vk)),
                Some(input::BindPress::Cancel) => ctrl.finish_binding(None),
                None => crate::menu::MenuSideEffects::default(),
            }
        } else if typing {
            let mut combined = crate::menu::MenuSideEffects::default();
            for ev in poller.poll_typing_events() {
                let step_fx = ctrl.handle_event(ev);
                combined.save_config |= step_fx.save_config;
                if step_fx.profiler_changed.is_some() {
                    combined.profiler_changed = step_fx.profiler_changed;
                }
                if step_fx.session_action.is_some() {
                    combined.session_action = step_fx.session_action;
                }
                combined.menu_closed |= step_fx.menu_closed;
                combined.text_edit_ended |= step_fx.text_edit_ended;
                combined.refresh_browser |= step_fx.refresh_browser;
                combined.refresh_news |= step_fx.refresh_news;
            }
            combined
        } else {
            poller.clear_typing_state();
            key_capture.reset();
            let digital = poller.poll_digital(
                hub,
                ctrl.config.menu_key,
                ctrl.config.pad_combo,
                ctrl.ui.menu.is_open() || crate::phone::apps::is_open(),
            );
            let mut step_fx = ctrl.step_held(digital, now_ms);

            // Allow direct Ctrl+V paste when highlighting a TextInput row (e.g. Join by Link).
            if ctrl.ui.menu.is_open()
                && !ctrl.ui.is_typing_text()
                && let Some(paste_ev) = poller.poll_direct_paste()
            {
                let pfx = ctrl.handle_event(paste_ev);
                step_fx.save_config |= pfx.save_config;
                step_fx.refresh_browser |= pfx.refresh_browser;
                step_fx.refresh_news |= pfx.refresh_news;
                if pfx.session_action.is_some() {
                    step_fx.session_action = pfx.session_action;
                }
            }
            step_fx
        };
        // The mouse in the menu (0.20.0); taken every loop so nothing old piles up while closed.
        let (mdx, mdy, mdowns, mwheel) = vicelink_hookhub::input::take_menu_mouse();
        let mfx = ctrl.handle_mouse(mdx, mdy, mdowns, mwheel);
        fx.save_config |= mfx.save_config;
        fx.refresh_browser |= mfx.refresh_browser;
        fx.refresh_news |= mfx.refresh_news;
        fx.menu_closed |= mfx.menu_closed;
        fx.text_edit_ended |= mfx.text_edit_ended;
        fx.keybinds_changed |= mfx.keybinds_changed;
        if mfx.profiler_changed.is_some() {
            fx.profiler_changed = mfx.profiler_changed;
        }
        if mfx.empty_world_changed.is_some() {
            fx.empty_world_changed = mfx.empty_world_changed;
        }
        if mfx.session_action.is_some() {
            fx.session_action = mfx.session_action;
        }
        if mfx.account_action.is_some() {
            fx.account_action = mfx.account_action;
        }

        // The phone (0.25.0): there while connected; its key; what it shows, and its choices done
        // as the menu does them.
        crate::phone::apps::set_live(ctrl.connected());
        crate::phone::apps::GAME_PHONE_TEST.store(ctrl.config.game_phone_test, std::sync::atomic::Ordering::Relaxed);
        crate::phone::in_hand::ENABLED.store(ctrl.config.phone_in_hand, std::sync::atomic::Ordering::Relaxed);
        let phone_down = ctrl.config.phone_key != 0 && input::key_down(ctrl.config.phone_key as i32) && input::foreground_is_our_process();
        // The game's phone key may be the up arrow, which moves in an open phone: it only opens.
        let by_game_key = crate::phone::apps::take_game_key() && !crate::phone::apps::is_open();
        if (phone_down && !phone_key_was) || by_game_key {
            ctrl.toggle_phone();
            let out = crate::phone::apps::is_open();
            logger.info(format!(
                "[phone] {} ({}; Player IDs known: {}, pictures shown: {})",
                if out { "taken out" } else { "put away or refused (menu open, typing or driving)" },
                if by_game_key { "the game's phone key" } else { "the phone key" },
                crate::player_ids::known(),
                crate::avatars::shown_count(),
            ));
        }
        phone_key_was = phone_down;
        if crate::phone::apps::live() != phone_live {
            phone_live = !phone_live;
            ctrl.sync_phone_pages();
        }
        if phone_live {
            if phone_published.is_none_or(|t: Instant| now.saturating_duration_since(t) >= std::time::Duration::from_millis(250)) {
                phone_published = Some(now);
                crate::phone::apps::publish(ctrl.phone_snapshot());
            }
            for req in crate::phone::apps::take_requests() {
                logger.info(format!("[phone] choice: {req:?}"));
                let pfx = ctrl.phone_request(req);
                fx.save_config |= pfx.save_config;
                fx.menu_closed |= pfx.menu_closed;
                if pfx.session_action.is_some() {
                    fx.session_action = pfx.session_action;
                }
            }
        }

        // Our in-process server's restart / shutdown countdown ran out: host again with the same
        // settings (StartHosting stops the old one first), or stop hosting. Once: either action
        // drops the old server, and a failed start shows its reason on the Host page.
        if fx.session_action.is_none()
            && let Some(kind) = host_mgr.exit_request()
        {
            if kind == vicelink_mp_server::ExitKind::Restart {
                logger.important("[server] restart: hosting again with the same settings");
                fx.session_action = Some(MenuSessionAction::StartHosting);
            } else {
                logger.important("[server] shutdown: hosting stopped");
                fx.session_action = Some(MenuSessionAction::StopHosting);
            }
        }
        if fx.session_action.is_none()
            && let Some(addr) = ctrl.take_rejoin(host_mgr.is_hosting())
        {
            logger.important("[server] update restart: joining the server again");
            // The first join remembered the server's key, so the rejoin is checked against that.
            fx.session_action = Some(crate::menu::MenuSessionAction::Join(addr, None));
        }

        if let Some(cmd) = duel_cmd
            && fx.session_action.is_none()
        {
            fx.session_action = Some(MenuSessionAction::SendChat(cmd.to_owned()));
        }
        if fx.menu_closed {
            arm_close_latch(0);
        }
        for line in ctrl.take_notes() {
            logger.info(line);
        }
        if fx.keybinds_changed {
            input::set_open_bindings(ctrl.config.menu_key, ctrl.config.pad_combo);
            logger.important(format!(
                "Keybinds: menu={} chat={} pad={}",
                crate::config::vk_display_name(ctrl.config.menu_key),
                crate::config::vk_display_name(ctrl.config.chat_key),
                ctrl.config.pad_combo.as_ini_str()
            ));
        }
        input::set_chat_key_block(if ctrl.session_connected() {
            ctrl.config.chat_key
        } else {
            0
        });
        input::set_console_key_block(if ctrl.session_connected() { [ctrl.config.console_key, 0x70] } else { [0, 0] });
        if fx.text_edit_ended {
            poller.clear_typing_state();
        }
        if let Some(enabled) = fx.profiler_changed {
            profiler().set_enabled(enabled);
            logger.important(format!("Profiler {}", if enabled { "enabled" } else { "disabled" }));
        }
        // A friend added by code was seen in a session: keep their id.
        if crate::friends::take_dirty() {
            ctrl.config.friends = crate::friends::friends();
            fx.save_config = true;
        }
        if fx.save_config {
            if let Err(e) = ctrl.config.save(&paths.ini_path) {
                logger.warn(format!("Failed to save mp.ini: {e}"));
            } else {
                logger.info(format!("Saved mp.ini (language={})", if ctrl.config.arabic { "ar" } else { "en" }));
            }
        }

        // Account (0.5.0): menu actions, page refresh, and a ticket for servers that check accounts.
        match fx.account_action {
            Some(crate::menu::AccountAction::SignIn) => {
                let log = logger.clone();
                crate::account::begin_sign_in(ctrl.config.master_url.clone(), move |m| log.info(m));
            }
            Some(crate::menu::AccountAction::Cancel) => crate::account::cancel(),
            Some(crate::menu::AccountAction::SignOut) => {
                crate::account::sign_out();
                logger.info("[account] signed out");
            }
            None => {}
        }
        // `|` (not `||`): both flags are taken.
        if crate::account::take_dirty() | crate::stats::take_dirty() {
            ctrl.sync_account_page();
        }
        // 0.13.0: the online profile is read once per sign-in before anything is sent.
        if let Some(token) = crate::account::token() {
            crate::online_profile::pull_if_needed(&ctrl.config.master_url, &token, logger.clone());
        }
        // Stats and character (0.7.0 / 0.13.0): to the online profile while signed in, at most
        // once a minute, and only after this sign-in's online copy was read.
        if let Some(token) = crate::account::token().filter(|t| crate::online_profile::ready(t))
            && let Some(body) = crate::stats::upload_due(Instant::now())
        {
            let url = ctrl.config.master_url.clone();
            let log = logger.clone();
            let _ = std::thread::Builder::new().name("mp-stats-upload".into()).spawn(move || {
                match crate::master::put_profile(&url, &token, body.as_bytes()) {
                    Ok(_) => log.info(format!("[stats] online profile updated: {body}")),
                    Err(e) => {
                        crate::stats::upload_failed();
                        if crate::stats::profile_too_big(&e) {
                            log.warn(format!("[stats] the server list takes only {} bytes per profile: fewer saved cars go online", crate::stats::OLD_PROFILE_MAX_BYTES));
                        }
                        log.warn(format!("[stats] profile not updated (retry in a minute): {e}"));
                    }
                }
            });
        }
        if !crate::chat::server_commands() {
            auth_requested = None;
        } else if let Some(tok) = crate::account::token().filter(|t| auth_requested.as_ref() != Some(t)) {
            auth_requested = Some(tok);
            let tx = auth_tx.clone();
            let log = logger.clone();
            crate::account::request_join_ticket(ctrl.config.master_url.clone(), move |line| { let _ = tx.send(line); }, move |m| log.warn(m));
        }
        // Server content (0.24.0): consent, the cache, and the files still to ask for.
        crate::content::pump(Instant::now());
        for l in crate::content::take_log() {
            logger.info(l);
        }
        let wants = crate::content::take_wants();
        for part in wants.chunks(vicelink_mp_proto::MAX_CONTENT_WANT) {
            if !bridge.send_reliable_event(vicelink_mp_proto::EventPayload::ContentWant { hashes: part.to_vec() }) {
                logger.warn("[content] a file request not sent (not connected)");
                break;
            }
        }
        // Resource client scripts' events (docs/MODDING.md): straight to the server, never shown.
        for line in crate::resources::take_outbox() {
            if !bridge.send_reliable_event(vicelink_mp_proto::EventPayload::Chat { text: line }) {
                logger.warn("[res] an event to the server not sent (not connected)");
                break;
            }
        }
        // Phone calls (0.25.0): "/phone" once per session. Straight to the server, never shown.
        for line in crate::calls::take_outbox() {
            if !crate::chat::server_commands() || !bridge.send_reliable_event(vicelink_mp_proto::EventPayload::Chat { text: line }) {
                logger.warn("[calls] /phone not sent (not connected)");
            }
        }
        // Join gate answers (0.20.0): "I agree", sign in. Straight to the server, never shown.
        for line in crate::gate::take_outbox() {
            if !crate::chat::server_commands() || !bridge.send_reliable_event(vicelink_mp_proto::EventPayload::Chat { text: line }) {
                logger.warn("[gate] answer not sent (not connected)");
            }
        }
        while let Ok(line) = auth_rx.try_recv() {
            // Only while still in a session that answers commands; never shown in chat.
            if crate::chat::server_commands()
                && !bridge.send_reliable_event(vicelink_mp_proto::EventPayload::Chat { text: line })
            {
                logger.warn("[account] ticket not sent (not connected)");
            }
        }

        // Every 30 s while the list is on screen (never while a fetch is on its way).
        ctrl.browser_tick(Instant::now(), &mut fx);
        // Fetch public server list off the UI thread whenever the browser opens or Refresh is pressed.
        if fx.refresh_browser && !browser_fetch_in_flight {
            browser_fetch_in_flight = true;
            browser_fetch_seq = browser_fetch_seq.wrapping_add(1);
            let req_seq = browser_fetch_seq;
            let master_url = ctrl.config.master_url.clone();
            let tx = browser_tx.clone();
            if let Err(e) = std::thread::Builder::new()
                .name("mp-master-list".into())
                .spawn(move || {
                    let res = crate::master::fetch_listed_servers(&master_url);
                    let _ = tx.send((req_seq, res));
                })
            {
                browser_fetch_in_flight = false;
                ctrl.apply_browser_result(Err(format!("fetch thread failed: {e}")));
            }
        }

        // Deliver any completed background server-list fetch without blocking.
        while let Ok((seq, res)) = browser_rx.try_recv() {
            if seq == browser_fetch_seq {
                browser_fetch_in_flight = false;
                match res {
                    Err(ref e) => logger.warn(format!("Server browser fetch failed: {e}")),
                    // What the list showed, so a "not in the browser" report can be checked.
                    Ok(ref list) => logger.info(format!(
                        "[browser] list: {} servers ({} co-op, {} through a tunnel)",
                        list.len(),
                        list.iter().filter(|s| s.entry.coop).count(),
                        list.iter().filter(|s| s.entry.uses_tunnel).count()
                    )),
                }
                ctrl.apply_browser_result(res);
            }
        }
        // News: the feed (16 KiB at most), then the first picture it names (exact size), each with
        // the list's HTTP timeout; one thread at a time, so a slow Worker never piles them up.
        if fx.refresh_news && !news_in_flight {
            let master_url = ctrl.config.master_url.clone();
            let tx = news_tx.clone();
            let spawned = std::thread::Builder::new().name("mp-news".into()).spawn(move || {
                let feed = crate::news::fetch(&master_url);
                let _ = tx.send(NewsMsg::Feed(feed));
            });
            match spawned {
                Ok(_) => news_in_flight = true,
                Err(e) => {
                    ctrl.apply_news(Err(format!("news thread failed: {e}")));
                }
            }
        }
        while let Ok(msg) = news_rx.try_recv() {
            match msg {
                NewsMsg::Feed(res) => {
                    news_in_flight = false;
                    if let Err(ref e) = res {
                        logger.warn(format!("[news] not loaded, showing this version's notes: {e}"));
                    }
                    if let Some((seq, id)) = ctrl.apply_news(res) {
                        let master_url = ctrl.config.master_url.clone();
                        let tx = news_tx.clone();
                        news_in_flight = std::thread::Builder::new()
                            .name("mp-news-image".into())
                            .spawn(move || {
                                let _ = tx.send(NewsMsg::Image(seq, crate::news::fetch_image(&master_url, &id)));
                            })
                            .is_ok();
                    }
                }
                NewsMsg::Image(seq, res) => {
                    news_in_flight = false;
                    match res {
                        Ok(rgba) => {
                            news_gen = news_gen.wrapping_add(1).max(1);
                            if renderer().set_news_image(news_gen, rgba) {
                                news_upload = Some((seq, news_gen));
                            }
                        }
                        Err(e) => logger.warn(format!("[news] picture not loaded, text only: {e}")),
                    }
                }
            }
        }
        // The picture is drawn only once the renderer copied it (the slot is blank before).
        if let Some((seq, generation)) = news_upload
            && renderer().news_image_uploaded() == generation
        {
            ctrl.news_image_ready(seq);
            news_upload = None;
        }

        // Server logos for the list on screen.
        if !logo_in_flight {
            let want = ctrl.take_logo_fetches();
            if !want.is_empty() {
                let master_url = ctrl.config.master_url.clone();
                let tx = logo_tx.clone();
                logo_in_flight = std::thread::Builder::new()
                    .name("mp-server-logos".into())
                    .spawn(move || {
                        for (id, hash) in want {
                            let res = crate::server_logos::fetch(&master_url, &id, &hash);
                            if tx.send(Some((hash, res))).is_err() {
                                return;
                            }
                        }
                        let _ = tx.send(None);
                    })
                    .is_ok();
            }
        }
        while let Ok(msg) = logo_rx.try_recv() {
            match msg {
                Some((hash, res)) => {
                    if let Some(why) = ctrl.apply_logo(&hash, res) {
                        logger.warn(format!("[browser] server logo {}: not shown ({why})", &hash[..12.min(hash.len())]));
                    }
                }
                None => logo_in_flight = false,
            }
        }
        if let Some((generation, sheet)) = ctrl.take_logo_sheet() {
            renderer().set_server_logos(generation, sheet);
        }
        ctrl.set_logos_uploaded(renderer().server_logos_uploaded());
        // Players' pictures (0.25.0): bounded fetches; an unreachable list only means no pictures.
        for line in crate::avatars::pump(&ctrl.config.master_url) {
            if line.ends_with(')') && line.contains(": ready") { logger.info(line) } else { logger.warn(line) }
        }
        if let Some((generation, sheet)) = crate::avatars::take_sheet() {
            renderer().set_avatars(generation, sheet);
        }
        crate::avatars::set_uploaded(renderer().avatars_uploaded());
        static FONT_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !FONT_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            logger.info(format!("[ui] menu font: {}", vicelink_mp_ui::font::FontAtlas::last_source()));
        }

        // Ping the list just shown (bounded in `net::probe`); a newer list stops the older round.
        if let Some((round, targets)) = ctrl.take_ping_targets() {
            if let Some(old) = ping_cancel.take() {
                old.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            crate::net::probe::spawn(round, targets, ping_tx.clone(), cancel.clone());
            ping_cancel = Some(cancel);
        }
        while let Ok((round, row, answer)) = ping_rx.try_recv() {
            ctrl.apply_ping(round, row, answer);
        }
        // The broadcast: one at a time; a refresh while one runs just uses its answers.
        if ctrl.take_lan_scan() && !lan_in_flight {
            let ports: Vec<u16> = [vicelink_mp_server::DEFAULT_PORT, ctrl.config.server_port].into_iter().collect::<std::collections::BTreeSet<_>>().into_iter().collect();
            let tx = lan_tx.clone();
            lan_in_flight = std::thread::Builder::new()
                .name("mp-browser-lan".into())
                .spawn(move || {
                    let _ = tx.send(crate::net::probe::lan_scan(&ports));
                })
                .is_ok();
        }
        while let Ok(found) = lan_rx.try_recv() {
            lan_in_flight = false;
            if let Err(ref why) = found {
                logger.info(format!("[browser] local network not searched: {why}"));
            }
            ctrl.apply_lan(found);
        }

        // Handle Host / Join / Leave / Copy Link actions requested from the menu.
        if let Some(action) = fx.session_action {
            match action {
                MenuSessionAction::StartHosting => {
                    host_error = None;
                    if let Some(prev) = active_net.take() {
                        prev.leave_in_background();
                    }
                    bridge.clear_connection();
                    host_mgr.stop();

                    match host_mgr.start(&ctrl.config, &paths, Some(logger.clone())) {
                        Ok(bound_port) => {
                            let target = JoinTarget::Udp {
                                host: "127.0.0.1".into(),
                                port: bound_port,
                                display: format!("127.0.0.1:{bound_port}"),
                            };
                            let display = target.display().to_owned();
                            let net_cfg = NetConfig {
                                caps: crate::net::client_caps(ctrl.config.pose_sync),
                                password: ctrl.config.server_password.clone(),
                                host_key: host_mgr.host_key(),
                                ..NetConfig::default()
                            };
                            match NetClient::connect(
                                target,
                                ctrl.config.player_name.clone(),
                                net_cfg,
                                Some(logger.clone()),
                                Some(profiler()),
                            ) {
                                Ok(net) => {
                                    bridge.publish_connection(
                                        net.queues().clone(),
                                        display,
                                        ctrl.config.player_name.clone(),
                                        true,
                                    );
                                    active_net = Some(net);
                                }
                                Err(e) => {
                                    logger.error(format!("Local host join failed: {e}"));
                                    host_mgr.stop();
                                    host_error = Some(e);
                                }
                            }
                        }
                        Err(e) => {
                            logger.error(format!("Host start failed: {e}"));
                            host_error = Some(e);
                        }
                    }
                }
                MenuSessionAction::StopHosting | MenuSessionAction::Leave => {
                    host_error = None;
                    if let Some(prev) = active_net.take() {
                        prev.leave_in_background();
                    }
                    bridge.clear_connection();
                    if host_mgr.is_hosting() {
                        host_mgr.stop();
                        logger.important("Stopped in-process mp-server");
                    }
                }
                MenuSessionAction::CopyHostLink(link) => match copy_to_clipboard(&link) {
                    Ok(()) => {
                        // A tunnel link hides the IP; a plain address is the host's own, kept out of the log.
                        let shown = if link.starts_with("https://") { link.as_str() } else { "<address hidden>" };
                        logger.info(format!("Copied host share link to clipboard: {shown}"));
                        ctrl.set_host_copy_feedback("Copied link to clipboard");
                    }
                    Err(e) => {
                        logger.warn(format!("Copy to clipboard failed: {e}"));
                        ctrl.set_host_copy_feedback(e);
                    }
                },
                MenuSessionAction::CopyAddress(addr) => {
                    // The address stays out of the log: a direct one is someone's IP.
                    match copy_to_clipboard(&addr) {
                        Ok(()) => ctrl.set_browser_note("Copied"),
                        Err(e) => {
                            logger.warn(format!("Copy to clipboard failed: {e}"));
                            ctrl.set_browser_note(&e);
                        }
                    }
                }
                MenuSessionAction::PickStory(who) => crate::coop::request_pick(who),
                MenuSessionAction::Join(raw, listed_key) => {
                    host_error = None;
                    match parse_join_target(&raw) {
                        Ok(target) => {
                            // From inside a session (Server Browser): the same leave as Leave /
                            // Stop Hosting, never blocking; the game ends the old session on the
                            // generation change before the new one attaches.
                            if let Some(prev) = active_net.take() {
                                logger.important("Leaving the current server to join another");
                                prev.leave_in_background();
                            }
                            bridge.clear_connection();
                            let was_hosting = host_mgr.is_hosting();
                            host_mgr.stop();
                            if was_hosting {
                                logger.important("Stopped in-process mp-server");
                            }

                            let display = target.display().to_owned();
                            let net_cfg = NetConfig {
                                caps: crate::net::client_caps(ctrl.config.pose_sync),
                                password: ctrl.join_password_for(&raw),
                                known_servers: Some(paths.data_dir.join(crate::net::known_servers::FILE_NAME)),
                                // (the content cache lives next to it: `crate::content`)
                                listed_key,
                                ..NetConfig::default()
                            };
                            match NetClient::connect(
                                target,
                                ctrl.config.player_name.clone(),
                                net_cfg,
                                Some(logger.clone()),
                                Some(profiler()),
                            ) {
                                Ok(net) => {
                                    bridge.publish_connection(
                                        net.queues().clone(),
                                        display,
                                        ctrl.config.player_name.clone(),
                                        false,
                                    );
                                    active_net = Some(net);
                                }
                                Err(e) => {
                                    logger.error(format!("Join failed: {e}"));
                                    ctrl.set_join_status(&e);
                                }
                            }
                        }
                        Err(e) => {
                            logger.warn(crate::logger::mask_ips(&format!("Invalid join address '{raw}': {e}")));
                            ctrl.set_join_status(&e);
                        }
                    }
                }
                MenuSessionAction::KickPlayer {
                    player_id,
                    player_name,
                } => {
                    let local_id = bridge.read_ui_snapshot().session.local_player_id;
                    if host_mgr.is_hosting() && player_id != 0 && player_id != local_id {
                        host_mgr.kick_player(
                            player_id,
                            Some(crate::menu::KICKED_BY_HOST_REASON.to_owned()),
                        );
                        logger.important(format!(
                            "Host kicked player '{player_name}' (id={player_id})"
                        ));
                    }
                }
                MenuSessionAction::SendLogs(note) => {
                    crate::report::start(paths.data_dir.clone(), paths.log_path.clone(), ctrl.config.to_log_string(), note, logger.clone());
                }
                MenuSessionAction::SendChat(text) if crate::resources::take_typed_command(&text) => {
                    // A running resource's own command: it runs on the game thread's next frame.
                }
                MenuSessionAction::SendChat(text) => {
                    let now_chat = Instant::now();
                    let (text, echo) = match crate::chat::prepare_outgoing(&text) {
                        crate::chat::Outgoing::Say(t) => (t, true),
                        crate::chat::Outgoing::Command(t) => (t, false),
                        crate::chat::Outgoing::Note(note) => {
                            if !note.is_empty() {
                                crate::chat::push_line("Chat", &note, now_chat);
                                ctrl.refresh_hud();
                            }
                            (String::new(), false)
                        }
                        crate::chat::Outgoing::SendLogs(note) => {
                            crate::report::start(paths.data_dir.clone(), paths.log_path.clone(), ctrl.config.to_log_string(), note, logger.clone());
                            (String::new(), false)
                        }
                    };
                    let payload =
                        vicelink_mp_proto::EventPayload::Chat { text: text.clone() };
                    if text.is_empty() {
                        // A local note only.
                    } else if bridge.send_reliable_event(payload) {
                        if echo {
                            let snap = bridge.read_ui_snapshot().session;
                            let me = if snap.local_player_name.is_empty() {
                                ctrl.config.player_name.clone()
                            } else {
                                snap.local_player_name
                            };
                            crate::chat::push_line(&me, &text, now_chat);
                            ctrl.refresh_hud();
                        }
                    } else {
                        logger.warn("Chat message not sent (not connected or queue full)");
                    }
                }
            }
        }

        // If `MainTick` has not attached yet (e.g. `rvas.json` absent or title still loading),
        // pump the headless fallback driver so Host/Join/Leave/HUD stay responsive.
        if !bridge.is_main_tick_active() {
            let mut budget = FrameBudget::start_frame();
            headless_driver.sync_from_bridge(bridge, Some(profiler()));
            headless_driver.tick(None, 0, &empty_rvas, &mut budget, Some(profiler()), now);
            headless_driver.publish_if_changed(bridge, now);
        }

        // Sync live session + Host page status + HUD into the menu controller.
        let ui_snap = bridge.read_ui_snapshot();

        // The session ended without a menu action (lost connection, server shut down, or a sync
        // module left, e.g. the mission lock refusing a mid-mission join): release the finished
        // net client and stop our in-process server so nothing keeps running with nobody in it.
        // Keyed on the worker thread having exited (not on the UI snapshot, which can still show
        // the previous session's "Disconnected" right after a new Join).
        if active_net.as_ref().is_some_and(|n| n.is_finished()) {
            if let Some(prev) = active_net.take() {
                prev.leave_in_background();
            }
            if host_mgr.is_hosting() {
                host_mgr.stop();
                logger.important("Session ended: stopped in-process mp-server");
            }
        }
        // Keep public-server heartbeat worker synced with live Public toggle & player count.
        host_mgr.sync_heartbeat(&ctrl.config);
        let host_snap = if let Some(ref err) = host_error {
            HostStatusSnapshot::error(ctrl.config.use_tunnel, err.clone())
        } else {
            host_mgr.status_snapshot(ctrl.config.use_tunnel)
        };
        ctrl.sync_session(&ui_snap.session, &host_snap, ui_snap.hud_notice.as_deref());

        // Refresh About page live fields at ~2 Hz while the menu is open.
        if ctrl.ui.menu.is_open() && now.duration_since(last_about_refresh) >= Duration::from_millis(500) {
            last_about_refresh = now;
            ctrl.update_about(AboutSnapshot {
                load_path: load_path.clone(),
                our_menu_detected,
                hookhub_owner: describe_hookhub_owner(hub, host_mode),
                player_pos: read_latest_player_pos(),
            });
        }

        // Sync HookHub input suppression flags & D3D12 overlay state (no-op if unchanged).
        sync_suppression_flags(
            ctrl.ui.menu.is_open() || crate::phone::apps::is_open(),
            ctrl.ui.is_typing_text() || ctrl.is_binding(),
        );
        r.sync_state(&ctrl.ui);

        // Flush 5-second profiler summary off the game/Present threads.
        profiler().maybe_flush(now, &logger);

        std::thread::sleep(poll_interval);
    }

    // Cleanly tear down active session and in-process server on exit.
    if let Some(net) = active_net.take() {
        net.leave();
    }
    bridge.clear_connection();
    host_mgr.stop();

    let _ = anim_timer.step(false, Instant::now());
    // Clear suppression and overlay on clean shutdown.
    sync_suppression_flags(false, false);
    input::set_chat_key_block(0);
    input::set_duel_key_block([0; 3]);
    let _ = hub.tick_shared_larp_hold(monotonic_ms());
    ctrl.ui.menu.close_menu();
    ctrl.ui.clear_hud();
    r.sync_state(&ctrl.ui);
}

// ---------------------------------------------------------------------------
// Clean Unload (called from DllMain DLL_PROCESS_DETACH when reserved == null)
// ---------------------------------------------------------------------------

/// Clean unload safe to invoke from `DllMain(DLL_PROCESS_DETACH)` when `reserved == null`
/// (`FreeLibrary`). Unregisters all HookHub callbacks, drains in-flight ticks, drops VEH, resets
/// GPU state, and signals background threads + logger to flush without joining threads under the
/// OS loader lock.
pub fn shutdown_from_dll_detach() {
    shutdown_inner(false);
}

/// Full clean unload (including joining background threads). Safe to call outside `DllMain`.
pub fn shutdown() {
    shutdown_inner(true);
}

fn shutdown_inner(join_threads: bool) {
    SHUTDOWN_REQUESTED.store(true, Ordering::Release);
    // Before the ticks are unhooked: their stopping is not a hang.
    crate::diag::stop_watcher(join_threads);
    sync_suppression_flags(false, false);
    if let Some(bridge) = SESSION_BRIDGE.get() {
        bridge.set_main_tick_active(false);
        bridge.clear_connection();
    }

    let (ui_thread, base_scan_thread, logger) = {
        let Ok(mut g) = handles().lock() else {
            return;
        };
        // 1. Unregister all HookHub callbacks first (drops wait for in_flight == 0).
        g.pose_debug = None;
        crate::pose::shutdown_shared_pose_hooks();
        // The field-notify entry jumps into this DLL: put it back before it goes.
        crate::script_thread::unhook();
        crate::phone::glass_watch::unhook();
        vicelink_game::traffic_gate::uninstall();
        crate::coop::set_pause_tick_ready(false);
        crate::crash_log::uninstall();
        g.pause_token = None;
        g.tick_token = None;
        g.present_token = None;
        g.input_token = None;

        // 2. Drop tick context and VEH guard strictly AFTER `tick_token` has drained (S5 §2.5).
        g.tick_ctx = None;
        g.veh_guard = None;

        (
            g.ui_thread.take(),
            g.base_scan_thread.take(),
            g.logger.take(),
        )
    };

    if join_threads {
        if let Some(h) = base_scan_thread {
            let _ = h.join();
        }
        if let Some(h) = ui_thread {
            let _ = h.join();
        }
    }

    if let Some(r) = RENDERER.get() {
        r.reset_gpu();
    }

    if let Some(log) = logger {
        log.important("Vice Link clean unload complete");
        if join_threads {
            log.shutdown();
        } else {
            log.flush();
        }
    }
}

/// While a HUD animation runs (the 1v1 3-2-1, the race countdown, cards sliding), the menu loop
/// asks Windows for a 1 ms timer (0.24.0): its 8 ms sleep otherwise rounds up to the system timer
/// step (often 15.6 ms), so the countdown redrew in uneven steps. Measures every animation.
#[derive(Default)]
struct AnimTimer {
    on: bool,
    since: Option<Instant>,
    last: Option<Instant>,
    frames: u32,
    worst_ms: f32,
}

impl AnimTimer {
    /// One loop pass; returns a log line when an animation ends.
    fn step(&mut self, animating: bool, now: Instant) -> Option<String> {
        if animating != self.on {
            self.on = animating;
            #[cfg(windows)]
            // SAFETY: plain calls, paired: begin when an animation starts, end when it stops.
            unsafe {
                if animating {
                    windows_sys::Win32::Media::timeBeginPeriod(1);
                } else {
                    windows_sys::Win32::Media::timeEndPeriod(1);
                }
            }
            if !animating {
                let line = self.since.map(|s| {
                    let secs = now.saturating_duration_since(s).as_secs_f32();
                    format!(
                        "[ui] animation drawn {} times in {secs:.1} s: every {:.1} ms on average, slowest step {:.1} ms (smooth needs about 16)",
                        self.frames,
                        if self.frames > 0 { secs * 1000.0 / self.frames as f32 } else { 0.0 },
                        self.worst_ms
                    )
                });
                *self = Self::default();
                return line;
            }
            self.since = Some(now);
        }
        if self.on {
            if let Some(l) = self.last {
                self.worst_ms = self.worst_ms.max(now.saturating_duration_since(l).as_secs_f32() * 1000.0);
            }
            self.last = Some(now);
            self.frames += 1;
        }
        None
    }
}
