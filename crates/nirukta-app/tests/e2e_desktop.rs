//! End-to-end tests on the real Windows desktop. They press real hotkeys, drive
//! Notepad and Edge and use the clipboard, so they are `#[ignore]`d:
//!
//! `cargo test -p nirukta-app --test e2e_desktop -- --ignored --test-threads=1`
//!
//! The fake Gemini endpoint runs inside the test process (same server as the
//! `nirukta-mock` binary); nirukta itself is the real binary with a temporary config.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use nirukta_mock::{MockServer, Script};
use nirukta_platform_win::clipboard::{Clipboard, Snapshot};
use nirukta_platform_win::foreground_window;
use nirukta_core::platform::{Rect, ScreenSnapshot};
use nirukta_platform_win::WinSnapshot;
use nirukta_platform_win::input::{self, VK_CONTROL, VK_END, VK_ESCAPE, VK_F24, VK_MENU, VK_SHIFT};
use serde_json::{Value, json};
use windows::ApplicationModel::DataTransfer::{Clipboard as WinClipboard, ClipboardHistoryItemsResultStatus};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint,
    FillRect, GetDC, GetPixel, HGDIOBJ, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowExW, GetForegroundWindow,
    GetClientRect, GetMessageW, GetSystemMetrics, GetWindowTextW, GetWindowThreadProcessId, PostQuitMessage,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, IsIconic, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, PostMessageW, GetWindowRect,
    RegisterClassExW, SW_RESTORE, SW_SHOWNOACTIVATE, SendMessageW, SetForegroundWindow, ShowWindow, TranslateMessage,
    WM_CLOSE, WM_GETTEXT, WM_GETTEXTLENGTH, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, HSTRING, w};

const BIN: &str = env!("CARGO_BIN_EXE_nirukta");

/// The binary under test; `NIRUKTA_BIN` points the run at another build (e.g. the release exe).
fn bin() -> std::ffi::OsString {
    std::env::var_os("NIRUKTA_BIN").unwrap_or_else(|| BIN.into())
}
const NOTEPAD: &str = r"C:\Windows\System32\notepad.exe";
const KEY_7: u16 = 0x37;
const KEY_8: u16 = 0x38;
const KEY_9: u16 = 0x39;
const KEY_A: u16 = 0x41;

// ---------------------------------------------------------------- preflight

unsafe extern "system" fn probe_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: forwards to the default procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Fails (does not skip) when the session is locked or the screen cannot be captured.
fn preflight() {
    nirukta_platform_win::init_dpi();
    // SAFETY: plain Win32 calls; every handle is released.
    unsafe {
        let desktop = OpenInputDesktop(Default::default(), false, windows::Win32::System::StationsAndDesktops::DESKTOP_ACCESS_FLAGS(0x100))
            .unwrap_or_else(|e| panic!("preflight: the input desktop is not reachable (session locked?): {e}"));
        let _ = CloseDesktop(desktop);

        let instance = GetModuleHandleW(None).unwrap().into();
        let colour = COLORREF(0x0000_80FF); // #FF8000
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(probe_proc),
            hInstance: instance,
            hbrBackground: CreateSolidBrush(colour),
            lpszClassName: w!("NirukaPreflight"),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let probe = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("NirukaPreflight"),
            w!("preflight"),
            WS_POPUP,
            300,
            300,
            80,
            80,
            None,
            None,
            Some(instance),
            None,
        )
        .expect("preflight: cannot create the probe window");
        let _ = ShowWindow(probe, SW_SHOWNOACTIVATE);
        let until = Instant::now() + Duration::from_millis(500);
        let mut msg = MSG::default();
        while Instant::now() < until {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            sleep(Duration::from_millis(10));
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, 10, 10);
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        let blit = BitBlt(mem, 0, 0, 10, 10, Some(screen), 320, 320, SRCCOPY);
        let pixel = GetPixel(mem, 5, 5);
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        let _ = DestroyWindow(probe);
        assert!(blit.is_ok(), "preflight: BitBlt from the screen failed (locked or no display)");
        assert!(pixel.0 != 0 && pixel.0 != 0xFFFF_FFFF, "preflight: captured pixel is black ({:#08x}); screen locked?", pixel.0);
        assert_eq!(pixel.0, colour.0, "preflight: expected the probe colour #FF8000, captured {:#08x}", pixel.0);
    }
}

// ---------------------------------------------------------------- windows helpers

fn title_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: buffer outlives the call.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn find_window(title_part: &str) -> Option<HWND> {
    struct Search {
        part: String,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam is the Search passed below.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        if unsafe { IsWindowVisible(hwnd) }.as_bool() && title_of(hwnd).contains(&search.part) {
            search.found = Some(hwnd);
            return false.into();
        }
        true.into()
    }
    let mut search = Search { part: title_part.to_string(), found: None };
    // SAFETY: the callback only runs during this call.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

fn wait_window(title_part: &str, secs: u64) -> HWND {
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        if let Some(h) = find_window(title_part) {
            return h;
        }
        sleep(Duration::from_millis(100));
    }
    panic!("window with `{title_part}` in its title did not appear");
}

fn raw(hwnd: HWND) -> i64 {
    hwnd.0 as isize as i64
}

/// Brings `hwnd` to the front without tapping Alt: a harmless F24 tap lets
/// `SetForegroundWindow` through, the input queues are attached for the call.
fn focus(hwnd: HWND) {
    for attempt in 0..6 {
        // SAFETY: plain Win32 calls on windows of this session.
        unsafe {
            if GetForegroundWindow() == hwnd {
                sleep(Duration::from_millis(250));
                return;
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            if attempt >= 1 {
                input::key(VK_F24, false);
                input::key(VK_F24, true);
            }
            let front = GetForegroundWindow();
            let front_thread = GetWindowThreadProcessId(front, None);
            let me = GetCurrentThreadId();
            let _ = AttachThreadInput(me, front_thread, true);
            let _ = SetForegroundWindow(hwnd);
            let _ = AttachThreadInput(me, front_thread, false);
        }
        sleep(Duration::from_millis(300));
    }
    panic!("cannot bring `{}` to the front", title_of(hwnd));
}

fn close_window(hwnd: HWND) {
    // SAFETY: posts WM_CLOSE to a window we opened.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

fn kill_tree(pid: u32) {
    let _ = Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).output();
}

/// Text of a window's Edit child (classic Notepad).
fn edit_text(edit: HWND) -> String {
    // SAFETY: WM_GETTEXT into a buffer of the announced size.
    unsafe {
        let len = SendMessageW(edit, WM_GETTEXTLENGTH, None, None).0 as usize;
        let mut buf = vec![0u16; len + 1];
        let got = SendMessageW(edit, WM_GETTEXT, Some(WPARAM(buf.len())), Some(LPARAM(buf.as_mut_ptr() as isize))).0 as usize;
        String::from_utf16_lossy(&buf[..got.min(len)])
    }
}

// ---------------------------------------------------------------- clipboard history

/// Waits for a WinRT operation while pumping this STA thread's messages.
fn await_op<T: windows::core::RuntimeType + 'static>(op: windows_future::IAsyncOperation<T>) -> T {
    let until = Instant::now() + Duration::from_secs(10);
    let mut msg = MSG::default();
    loop {
        // SAFETY: drains this thread's own queue.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if op.Status().unwrap() != windows_future::AsyncStatus::Started {
            return op.GetResults().expect("WinRT operation failed");
        }
        assert!(Instant::now() < until, "WinRT operation timed out");
        sleep(Duration::from_millis(5));
    }
}

/// Texts currently in the Windows clipboard history (Win+V), newest first.
fn history() -> Vec<String> {
    // The clipboard WinRT classes are single-threaded: use a thread of their own.
    std::thread::spawn(|| {
        // SAFETY: initializes COM for this fresh thread.
        unsafe {
            let _ = RoInitialize(RO_INIT_SINGLETHREADED);
        }
        let result = await_op(WinClipboard::GetHistoryItemsAsync().expect("history call"));
        assert_eq!(result.Status().unwrap(), ClipboardHistoryItemsResultStatus::Success, "clipboard history is not readable");
        let mut out = vec![];
        for item in result.Items().unwrap() {
            let content = item.Content().unwrap();
            if content.Contains(&HSTRING::from("Text")).unwrap_or(false)
                && let Ok(op) = content.GetTextAsync()
            {
                out.push(await_op(op).to_string());
            }
        }
        out
    })
    .join()
    .expect("history thread")
}

// ---------------------------------------------------------------- apps under test

struct Notepad {
    child: Child,
    hwnd: HWND,
    edit: HWND,
    file: PathBuf,
}

impl Notepad {
    fn open(dir: &Path, name: &str, text: &str) -> Notepad {
        let file = dir.join(name);
        std::fs::write(&file, text).unwrap();
        let child = Command::new(NOTEPAD).arg(&file).spawn().expect("cannot start notepad");
        let hwnd = wait_window(name, 20);
        // SAFETY: looks up the Edit child of our Notepad window.
        let edit = unsafe { FindWindowExW(Some(hwnd), None, w!("Edit"), None) }.expect("notepad has no Edit control");
        sleep(Duration::from_millis(500));
        focus(hwnd);
        Notepad { child, hwnd, edit, file }
    }

    fn select_all(&self) {
        input::chord(&[VK_CONTROL, KEY_A]);
        sleep(Duration::from_millis(150));
    }

    fn text(&self) -> String {
        edit_text(self.edit)
    }
}

impl Drop for Notepad {
    fn drop(&mut self) {
        close_window(self.hwnd);
        let until = Instant::now() + Duration::from_secs(4);
        while Instant::now() < until && matches!(self.child.try_wait(), Ok(None)) {
            sleep(Duration::from_millis(100));
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            kill_tree(self.child.id());
        }
        let _ = std::fs::remove_file(&self.file);
    }
}

struct Edge {
    child: Child,
    hwnd: HWND,
    _profile: tempfile::TempDir,
}

impl Edge {
    fn exe() -> PathBuf {
        [r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe", r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.exists())
            .expect("msedge.exe not found")
    }

    /// Opens the fixture page with `text` as the pre-selected paragraph in a private
    /// window of its own browser process (own profile directory), so closing it never
    /// touches the user's Edge.
    fn open(text: &str) -> Edge {
        let profile = tempfile::tempdir().unwrap();
        let page = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/select.html").replace('\\', "/");
        let url = format!("file:///{page}?t={}", text.replace(' ', "%20"));
        let child = Command::new(Self::exe())
            .arg("--new-window")
            .arg("--inprivate")
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .args(["--no-first-run", "--no-default-browser-check", "--disable-extensions"])
            .arg(url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("cannot start msedge");
        let hwnd = wait_window("NirukaE2E", 30);
        sleep(Duration::from_millis(1500));
        focus(hwnd);
        Edge { child, hwnd, _profile: profile }
    }
}

impl Drop for Edge {
    fn drop(&mut self) {
        close_window(self.hwnd);
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until && matches!(self.child.try_wait(), Ok(None)) {
            sleep(Duration::from_millis(100));
        }
        // Only the process tree this test started (its own profile), never the user's browser.
        kill_tree(self.child.id());
    }
}

// ---------------------------------------------------------------- nirukta + mock

const DEFAULT_KEYS: [&str; 3] = ["Ctrl+Alt+Shift+7", "Ctrl+Alt+Shift+8", "Ctrl+Alt+Shift+9"];

/// The provider the mock is configured as: `groq` (default) or `gemini` (env `NIRUKTA_E2E_PROVIDER`).
fn e2e_provider() -> &'static str {
    if std::env::var("NIRUKTA_E2E_PROVIDER").is_ok_and(|v| v == "gemini") { "gemini" } else { "groq" }
}

/// A full config file for the test instance: hotkeys `[translate, region, proofread]`,
/// extra `[popup]` lines and an optional `models` line of the provider's table.
/// `endpoint` is the base URL of the mock; Groq uses its OpenAI-compatible route.
fn render_config(hotkeys: [&str; 3], popup_toml: &str, endpoint: &str, keys: &Path, models_toml: &str) -> String {
    let [translate, region, proofread] = hotkeys;
    let keys = keys.display();
    let provider = e2e_provider();
    let endpoint = if provider == "groq" { format!("{endpoint}/openai/v1") } else { endpoint.to_string() };
    format!(
        "[hotkeys]\ntranslate = \"{translate}\"\nregion = \"{region}\"\nproofread = \"{proofread}\"\n\n\
         [popup]\n{popup_toml}\n\n\
         [engine]\nprovider = \"{provider}\"\ntimeout_s = 10\n\n\
         [{provider}]\nendpoint = \"{endpoint}\"\nkeys_file = '{keys}'\n{models_toml}\n\n\
         [log]\nlevel = \"debug\"\n"
    )
}

struct App {
    _mock: MockServer,
    _rt: tokio::runtime::Runtime,
    dir: tempfile::TempDir,
    keys: PathBuf,
    config: PathBuf,
    instance: String,
    child: std::sync::Mutex<Child>,
    clipboard: Clipboard,
}

impl App {
    fn start(proofread_answer: Option<&str>) -> App {
        Self::start_cfg(proofread_answer, "")
    }

    /// `popup_toml`: extra lines of the `[popup]` table.
    fn start_cfg(proofread_answer: Option<&str>, popup_toml: &str) -> App {
        Self::start_full(proofread_answer, popup_toml, None)
    }

    /// `endpoint`: replaces the mock's URL in the config (e.g. a closed port).
    fn start_full(proofread_answer: Option<&str>, popup_toml: &str, endpoint: Option<&str>) -> App {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let mock = rt.block_on(MockServer::start(0)).expect("mock server");
        let mut script = Script { chunk_delay_ms: 5, ..Script::default() };
        if let Some(a) = proofread_answer {
            script.answers.insert("proofread".into(), a.into());
        }
        mock.set_script(script);

        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("keys.json");
        std::fs::write(&keys, json!({"keys": ["fake-key-one", "fake-key-two"]}).to_string()).unwrap();
        let config = dir.path().join("config.toml");
        let endpoint = endpoint.map_or_else(|| mock.url(), String::from);
        std::fs::write(&config, render_config(DEFAULT_KEYS, popup_toml, &endpoint, &keys, "")).unwrap();
        let instance = format!("e2e{}", std::process::id());
        let child = Command::new(bin())
            .arg("--config")
            .arg(&config)
            .env("NIRUKTA_INSTANCE", &instance)
            .env("NIRUKTA_LOG_DIR", dir.path().join("logs"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.path().join("stderr.txt")).unwrap())
            .spawn()
            .expect("cannot start nirukta");
        let app = App {
            _mock: mock,
            _rt: rt,
            dir,
            keys,
            config,
            instance,
            child: std::sync::Mutex::new(child),
            clipboard: Clipboard::new().unwrap(),
        };
        let until = Instant::now() + Duration::from_secs(15);
        let state = loop {
            if let Some(s) = app.try_cli("state") {
                break s;
            }
            assert!(Instant::now() < until, "nirukta never answered");
            assert!(matches!(app.child.lock().unwrap().try_wait(), Ok(None)), "nirukta exited early");
            sleep(Duration::from_millis(100));
        };
        assert_eq!(state["hotkeys"]["status"], "ok", "hotkeys not registered: {}", state["hotkeys"]);
        app
    }

    fn try_cli(&self, cmd: &str) -> Option<Value> {
        for attempt in 0..4 {
            if attempt > 0 {
                sleep(Duration::from_millis(100));
            }
            if let Some(v) = self.cli_once(cmd) {
                return Some(v);
            }
        }
        None
    }

    fn cli_once(&self, cmd: &str) -> Option<Value> {
        let out = Command::new(bin())
            .arg("--config")
            .arg(&self.config)
            .args(cmd.split(' '))
            .env("NIRUKTA_INSTANCE", &self.instance)
            .output()
            .ok()?;
        serde_json::from_slice(&out.stdout).ok()
    }

    fn cli(&self, cmd: &str) -> Value {
        self.try_cli(cmd).unwrap_or_else(|| panic!("`{cmd}` got no JSON reply"))
    }

    fn state(&self) -> Value {
        self.cli("state")
    }

    /// Rewrites the config file of the running app (hot reload picks it up).
    fn write_config(&self, hotkeys: [&str; 3], popup_toml: &str, models_toml: &str) {
        let text = render_config(hotkeys, popup_toml, &self._mock.url(), &self.keys, models_toml);
        std::fs::write(&self.config, text).unwrap();
    }

    /// Waits until a config newer than `generation` is applied; returns the state.
    fn wait_applied(&self, generation: u64) -> Value {
        self.wait_for("config applied", 10, |s| s["config_generation"].as_u64().is_some_and(|g| g > generation))
    }

    fn generation(&self) -> u64 {
        self.state()["config_generation"].as_u64().unwrap()
    }

    /// Everything the app logged so far.
    fn log_text(&self) -> String {
        let mut text = String::new();
        if let Ok(rd) = std::fs::read_dir(self.dir.path().join("logs")) {
            for e in rd.flatten() {
                text.push_str(&std::fs::read_to_string(e.path()).unwrap_or_default());
            }
        }
        text
    }

    /// Polls `state` until `done` accepts it.
    fn wait_for(&self, what: &str, secs: u64, done: impl Fn(&Value) -> bool) -> Value {
        let until = Instant::now() + Duration::from_secs(secs);
        loop {
            let s = self.try_cli("state").unwrap_or(Value::Null);
            if done(&s) {
                return s;
            }
            assert!(Instant::now() < until, "timeout waiting for {what}; last state: {s:#}
{}", self.log_tail());
            sleep(Duration::from_millis(40));
        }
    }

    fn log_tail(&self) -> String {
        let dir = self.dir.path().join("logs");
        let mut text = String::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                text.push_str(&std::fs::read_to_string(e.path()).unwrap_or_default());
            }
        }
        text.push_str(&format!("
child status: {:?}
", self.child.lock().unwrap().try_wait()));
        text.push_str(&std::fs::read_to_string(self.dir.path().join("stderr.txt")).unwrap_or_default());
        text.lines().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.try_cli("quit");
        let until = Instant::now() + Duration::from_secs(5);
        let mut child = self.child.lock().unwrap();
        while Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
            sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn nonce() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.subsec_nanos() % 90_000 + 10_000)
}

fn press_hotkey(key: u16) -> Instant {
    let t = Instant::now();
    input::chord(&[VK_CONTROL, VK_MENU, VK_SHIFT, key]);
    t
}

fn sentinel() -> String {
    format!("NIRUKTA-SENTINEL-{}-clipboard-must-survive", nonce())
}

/// Common body of the translate tests: `host_selected` has the text selected in
/// `host_hwnd`, which is in front.
fn translate_and_check(app: &App, host_hwnd: HWND, selected: &str, label: &str) {
    let sentinel = sentinel();
    app.clipboard.set_text(&sentinel).unwrap();
    let before: Snapshot = app.clipboard.snapshot().unwrap();
    assert_eq!(before.unicode_bytes().map(<[u8]>::len), Some((sentinel.encode_utf16().count() + 1) * 2));
    let history_before = history();
    assert!(!history_before.iter().any(|t| t.contains(&sentinel)), "sentinel leaked into history by our own tagged write");

    assert_eq!(foreground_window() as i64, raw(host_hwnd), "{label}: host window is not in front before the hotkey");
    let t0 = press_hotkey(KEY_7);
    let state = app.wait_for("phase shown", 30, |s| matches!(s["phase"].as_str(), Some("shown" | "error")));
    let observed = t0.elapsed();
    assert_eq!(state["phase"], "shown", "{label}: run ended in error: {state:#}\n{}", app.log_tail());
    let popup_up = app.wait_for("popup visible", 5, |s| s["popup_visible"] == true);
    println!(
        "[{label}] hotkey->shown observed {} ms (app: selection {} ms, first text {} ms, shown {} ms); popup rect {}",
        observed.as_millis(),
        state["selection_ms"],
        state["first_delta_ms"],
        state["shown_ms"],
        popup_up["window_rect"]
    );

    assert_eq!(state["mode"], "translate");
    assert_eq!(state["last_text"].as_str().map(str::trim), Some(selected.trim()), "{label}: selection text");
    let sections = state["sections"].as_array().unwrap();
    let translation = sections.iter().find(|s| s["name"] == "translation").unwrap_or_else(|| panic!("no translation section: {state:#}"));
    assert!(translation["markdown"].as_str().unwrap().contains(selected.trim()), "mock answer should echo the text");
    assert_eq!(state["foreground_at_hotkey"].as_i64(), Some(raw(host_hwnd)), "{label}: remembered window");
    assert_eq!(state["foreground_now"].as_i64(), Some(raw(host_hwnd)), "{label}: focus must stay in the host window");
    assert_eq!(foreground_window() as i64, raw(host_hwnd));
    assert!(state["engine"]["models"].is_object(), "usage summary missing");
    let rect = &popup_up["window_rect"];
    assert!(rect["w"].as_u64().unwrap() > 100 && rect["h"].as_u64().unwrap() > 40, "popup rect {rect}");

    let after = app.clipboard.snapshot().unwrap();
    assert_eq!(after.unicode_bytes(), before.unicode_bytes(), "{label}: clipboard text must be restored byte for byte");
    assert_eq!(after.items, before.items, "{label}: clipboard formats must be restored");

    sleep(Duration::from_millis(1500));
    let hist = history();
    assert!(!hist.iter().any(|t| t.contains(&sentinel)), "{label}: sentinel found in clipboard history");
    assert!(!hist.iter().any(|t| t.contains(selected.trim())), "{label}: selection found in clipboard history");

    assert_eq!(app.cli("hide")["ok"], true);
    let hidden = app.wait_for("popup hidden", 5, |s| s["popup_visible"] == false);
    assert_eq!(hidden["phase"], "idle");
}

// ---------------------------------------------------------------- tests

#[test]
#[ignore = "needs the real desktop"]
fn a_notepad_translate() {
    preflight();
    let app = App::start(None);
    let selected = format!("Nirukta e2e quick brown fox {} jumps over the lazy dog.", nonce());
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_a_{}.txt", nonce()), &selected);
    notepad.select_all();
    translate_and_check(&app, notepad.hwnd, &selected, "notepad");
}

#[test]
#[ignore = "needs the real desktop"]
fn b_edge_translate() {
    preflight();
    let app = App::start(None);
    let selected = format!("Nirukta e2e fixture paragraph {} for the translate hotkey in a browser page.", nonce());
    let edge = Edge::open(&selected);
    translate_and_check(&app, edge.hwnd, &selected, "edge");
}

#[test]
#[ignore = "needs the real desktop"]
fn c_notepad_proofread_replace() {
    preflight();
    let n = nonce();
    let corrected = format!("This is a test sentence from Nirukta e2e {n}.");
    let app = App::start(Some(&format!("[[corrected]]\n{corrected}\n[[changes]]\n- Ths -> This: typo\n")));
    let planted = format!("Ths is a tset sentense from Nirukta e2e {n}.");
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_c_{n}.txt"), &planted);
    notepad.select_all();

    let sentinel = sentinel();
    app.clipboard.set_text(&sentinel).unwrap();
    let before = app.clipboard.snapshot().unwrap();

    let t0 = press_hotkey(KEY_9);
    let state = app.wait_for("phase shown", 30, |s| matches!(s["phase"].as_str(), Some("shown" | "error")));
    assert_eq!(state["phase"], "shown", "proofread failed: {state:#}\n{}", app.log_tail());
    println!("[proofread] hotkey->shown observed {} ms (app: selection {} ms, shown {} ms)", t0.elapsed().as_millis(), state["selection_ms"], state["shown_ms"]);
    assert_eq!(state["mode"], "proofread");
    assert_eq!(state["last_text"].as_str().map(str::trim), Some(planted.as_str()));
    let sections = state["sections"].as_array().unwrap();
    let section = sections.iter().find(|s| s["name"] == "corrected").unwrap_or_else(|| panic!("no corrected section: {state:#}"));
    assert_eq!(section["markdown"].as_str().unwrap().trim(), corrected);
    app.wait_for("popup visible", 5, |s| s["popup_visible"] == true);
    assert_eq!(notepad.text(), planted, "nothing is replaced before the command");
    assert_eq!(foreground_window() as i64, raw(notepad.hwnd));

    let t1 = Instant::now();
    let reply = app.cli("replace");
    assert_eq!(reply["ok"], true, "replace failed: {reply}\n{}", app.log_tail());
    println!("[proofread] replace command took {} ms", t1.elapsed().as_millis());
    sleep(Duration::from_millis(300));
    assert_eq!(notepad.text(), corrected, "Notepad text after Replace");
    assert_eq!(foreground_window() as i64, raw(notepad.hwnd));
    let after = app.clipboard.snapshot().unwrap();
    assert_eq!(after.items, before.items, "clipboard must be restored after the paste");
    let state = app.state();
    assert_eq!(state["popup_visible"], false, "popup closes after Replace");

    sleep(Duration::from_millis(1200));
    let hist = history();
    assert!(!hist.iter().any(|t| t.contains(&sentinel) || t.contains(&corrected) || t.contains(&planted)), "clipboard history polluted");
}

#[test]
#[ignore = "needs the real desktop"]
fn d_region_hotkey_sets_mode() {
    preflight();
    let app = App::start(None);
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_d_{}.txt", nonce()), "region test");
    press_hotkey(KEY_8);
    let state = app.wait_for("overlay shown", 10, |s| s["overlay_ms"].is_number());
    assert_eq!(state["mode"], "region");
    assert_eq!(state["phase"], "reading");
    assert_eq!(state["foreground_at_hotkey"].as_i64(), Some(raw(notepad.hwnd)));
    sleep(Duration::from_millis(200));
    cancel_overlay(&app);
    assert_eq!(foreground_window() as i64, raw(notepad.hwnd), "focus returns to the window used before the hotkey");
    assert_eq!(notepad.text(), "region test");
}

// ---------------------------------------------------------------- region tests

/// A topmost window painted with a fixed pattern (colour stripes above, a
/// checkerboard below, no text) at a known physical rectangle.
struct Pattern {
    hwnd: HWND,
    rect: Rect,
    thread: Option<std::thread::JoinHandle<()>>,
}

unsafe extern "system" fn pattern_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: standard paint handling on the window's own thread.
    unsafe {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                const COLOURS: [u32; 8] = [0x2030e0, 0x20b0f0, 0x30c060, 0xd0a020, 0xc04080, 0x808080, 0x10e0e0, 0xe0e0e0];
                let half = client.bottom / 2;
                let mut x = 0;
                let mut i = 0usize;
                while x < client.right {
                    let brush = CreateSolidBrush(COLORREF(COLOURS[i % COLOURS.len()]));
                    let r = RECT { left: x, top: 0, right: (x + 37).min(client.right), bottom: half };
                    FillRect(hdc, &r, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                    x += 37;
                    i += 1;
                }
                let (dark, light) = (CreateSolidBrush(COLORREF(0x101010)), CreateSolidBrush(COLORREF(0xf0f0f0)));
                let (mut cy, mut row) = (half, 0);
                while cy < client.bottom {
                    let (mut cx, mut col) = (0, 0);
                    while cx < client.right {
                        let r = RECT { left: cx, top: cy, right: (cx + 7).min(client.right), bottom: (cy + 7).min(client.bottom) };
                        FillRect(hdc, &r, if (row + col) % 2 == 0 { dark } else { light });
                        cx += 7;
                        col += 1;
                    }
                    cy += 7;
                    row += 1;
                }
                let _ = DeleteObject(HGDIOBJ(dark.0));
                let _ = DeleteObject(HGDIOBJ(light.0));
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

impl Pattern {
    fn open(rect: Rect) -> Pattern {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            // SAFETY: a window and its message loop on this thread.
            unsafe {
                let instance = GetModuleHandleW(None).unwrap().into();
                let class = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(pattern_proc),
                    hInstance: instance,
                    lpszClassName: w!("NirukaPattern"),
                    ..Default::default()
                };
                RegisterClassExW(&class);
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("NirukaPattern"),
                    w!("pattern"),
                    WS_POPUP,
                    rect.x,
                    rect.y,
                    rect.w as i32,
                    rect.h as i32,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .expect("cannot create the pattern window");
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                tx.send(hwnd.0 as isize).unwrap();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        let hwnd = HWND(rx.recv_timeout(Duration::from_secs(5)).expect("pattern window") as *mut _);
        sleep(Duration::from_millis(400));
        Pattern { hwnd, rect, thread: Some(thread) }
    }
}

impl Drop for Pattern {
    fn drop(&mut self) {
        close_window(self.hwnd);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Sends one absolute mouse move to the physical pixel `(x, y)`.
fn mouse_to(x: i32, y: i32) {
    // SAFETY: plain metric queries.
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let norm = |v: i32, origin: i32, size: i32| (((v - origin) as i64 * 65536 + size as i64 - 1) / size as i64) as i32;
    mouse_event(norm(x, vx, vw), norm(y, vy, vh), MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
    sleep(Duration::from_millis(12));
}

fn mouse_event(dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    };
    // SAFETY: one fully initialized INPUT and its real size.
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

fn mouse_button(down: bool) {
    mouse_event(0, 0, if down { MOUSEEVENTF_LEFTDOWN } else { MOUSEEVENTF_LEFTUP });
    sleep(Duration::from_millis(30));
}

/// Esc on the overlay; waits until the app is idle again.
fn cancel_overlay(app: &App) {
    input::key(VK_ESCAPE, false);
    sleep(Duration::from_millis(30));
    input::key(VK_ESCAPE, true);
    app.wait_for("idle after Esc", 5, |s| s["phase"] == "idle");
    sleep(Duration::from_millis(250));
}

fn sha_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
#[ignore = "needs the real desktop"]
fn e_region_drag() {
    preflight();
    let app = App::start(None);
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_e_{}.txt", nonce()), "region drag");
    let pattern = Pattern::open(Rect { x: 200, y: 160, w: 640, h: 420 });
    let before = foreground_window();
    assert_eq!(before as i64, raw(notepad.hwnd), "Notepad must be in front before the hotkey");

    // The overlay opens on the monitor under the cursor: put the cursor over the pattern.
    mouse_to(pattern.rect.x + 320, pattern.rect.y + 40);
    sleep(Duration::from_millis(100));
    let reference = WinSnapshot::capture_cursor_monitor().expect("reference capture");
    let origin = reference.screen_rect();

    let t0 = press_hotkey(KEY_8);
    let state = app.wait_for("overlay shown", 10, |s| s["overlay_ms"].is_number());
    println!(
        "[region] hotkey->overlay observed {} ms (app: overlay {} ms, capture {} ms)",
        t0.elapsed().as_millis(),
        state["overlay_ms"],
        state["capture_ms"]
    );
    assert_eq!(state["phase"], "reading");
    assert_eq!(state["foreground_at_hotkey"].as_i64(), Some(raw(notepad.hwnd)));
    sleep(Duration::from_millis(250));

    // A real drag: press, wander through several points, release.
    let (x0, y0) = (pattern.rect.x + 57, pattern.rect.y + 43);
    let (x1, y1) = (pattern.rect.x + 57 + 301, pattern.rect.y + 43 + 187);
    mouse_to(x0, y0);
    mouse_button(true);
    for step in 1..=10 {
        mouse_to(x0 + (x1 - x0) * step / 10, y0 + (y1 - y0) * step / 10);
    }
    mouse_to(x1 + 20, y1 + 15);
    mouse_to(x1, y1);
    sleep(Duration::from_millis(50));
    mouse_button(false);

    let state = app.wait_for("phase shown", 30, |s| matches!(s["phase"].as_str(), Some("shown" | "error")));
    assert_eq!(state["phase"], "shown", "region run failed: {state:#}\n{}", app.log_tail());
    assert_eq!(state["mode"], "region");
    let r = &state["region_rect"];
    let (rx, ry, rw, rh) = (r["x"].as_i64().unwrap(), r["y"].as_i64().unwrap(), r["w"].as_i64().unwrap(), r["h"].as_i64().unwrap());
    let near = |a: i64, b: i32| (a - i64::from(b)).abs() <= 1;
    assert!(near(rw, x1 - x0) && near(rh, y1 - y0), "reported size {rw}x{rh}, dragged {}x{}", x1 - x0, y1 - y0);
    assert!(near(rx, x0) && near(ry, y0), "reported origin {rx},{ry}, dragged {x0},{y0}");
    assert_eq!(state["png_width"].as_i64(), Some(rw));
    assert_eq!(state["png_height"].as_i64(), Some(rh));

    let requests = app._mock.requests();
    assert_eq!(requests.len(), 1, "exactly one request: {requests:#?}");
    let req = &requests[0];
    assert_eq!(req.mode, "region");
    let image = req.image.as_ref().expect("the request carries an image");
    assert_eq!((i64::from(image.width), i64::from(image.height)), (rw, rh), "PNG size must equal the reported rect");

    // Same encoder on the reference pixels: equal bytes mean equal RGBA pixels.
    let local = Rect { x: rx as i32 - origin.x, y: ry as i32 - origin.y, w: rw as u32, h: rh as u32 };
    let expected = reference.crop_png(local).expect("reference crop");
    assert_eq!(image.sha256, sha_hex(&expected), "PNG pixels differ from the reference crop of {local:?}");

    app.wait_for("popup visible", 5, |s| s["popup_visible"] == true);
    assert_eq!(foreground_window(), before, "focus must return to the window used before the hotkey");
    assert_eq!(app.state()["foreground_now"].as_i64(), Some(raw(notepad.hwnd)));
    println!(
        "[region] rect {rx},{ry} {rw}x{rh}; png {} bytes; overlay {} ms, capture {} ms; shown {} ms",
        state["png_bytes"], state["overlay_ms"], state["capture_ms"], state["shown_ms"]
    );
    assert_eq!(app.cli("hide")["ok"], true);
}

#[test]
#[ignore = "needs the real desktop"]
fn f_region_esc_cancels() {
    preflight();
    let app = App::start(None);
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_f_{}.txt", nonce()), "region esc");
    let before = foreground_window();
    assert_eq!(before as i64, raw(notepad.hwnd));
    press_hotkey(KEY_8);
    app.wait_for("overlay shown", 10, |s| s["overlay_ms"].is_number());
    sleep(Duration::from_millis(250));
    cancel_overlay(&app);
    sleep(Duration::from_millis(500));
    assert!(app._mock.requests().is_empty(), "a cancelled region must not reach the engine");
    let state = app.state();
    assert_eq!(state["phase"], "idle");
    assert_eq!(state["popup_visible"], false);
    assert!(state["region_rect"].is_null());
    assert_eq!(foreground_window(), before, "focus must return to the window used before the hotkey");
    assert_eq!(notepad.text(), "region esc");
}

// ---------------------------------------------------------------- popup tests

use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{SetCursorPos, WindowFromPoint};

/// Work area and scale factor of the monitor `hwnd` is on, asked from the system directly.
fn work_and_scale(hwnd: HWND) -> (Rect, f32) {
    // SAFETY: plain queries into locals.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        assert!(GetMonitorInfoW(monitor, &mut info).as_bool());
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).expect("monitor dpi");
        let r = info.rcWork;
        (Rect { x: r.left, y: r.top, w: (r.right - r.left) as u32, h: (r.bottom - r.top) as u32 }, dx as f32 / 96.0)
    }
}

fn rect_of(v: &Value) -> Rect {
    Rect { x: v["x"].as_i64().unwrap() as i32, y: v["y"].as_i64().unwrap() as i32, w: v["w"].as_u64().unwrap() as u32, h: v["h"].as_u64().unwrap() as u32 }
}

fn park_cursor() {
    // SAFETY: moves the real cursor to the top-left corner, far from the popup corner.
    unsafe {
        let _ = SetCursorPos(8, 8);
    }
    sleep(Duration::from_millis(100));
}

fn cursor_to(x: i32, y: i32) {
    // SAFETY: moves the real cursor.
    unsafe {
        let _ = SetCursorPos(x, y);
    }
}

/// Selects `text` in a fresh Notepad, runs the translate hotkey and waits for the finished popup.
fn show_translation(app: &App, text: &str, tag: &str) -> (Notepad, Value) {
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_{tag}_{}.txt", nonce()), text);
    notepad.select_all();
    park_cursor();
    press_hotkey(KEY_7);
    app.wait_for("phase shown", 40, |s| matches!(s["phase"].as_str(), Some("shown" | "error")));
    let state = app.wait_for("popup visible", 5, |s| s["popup"]["shown"] == true);
    sleep(Duration::from_millis(300));
    (notepad, state)
}

fn words(n: usize) -> String {
    (0..n).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ")
}

#[test]
#[ignore = "needs the real desktop"]
fn g_popup_corner_and_fit() {
    preflight();
    let app = App::start(None);
    let mut seen: Vec<(u32, u32, bool)> = vec![];
    for (label, text) in [("short", "A short sentence, nothing more.".to_string()), ("medium", words(60)), ("long", words(900))] {
        let (notepad, state) = show_translation(&app, &text, label);
        let (work, scale) = work_and_scale(notepad.hwnd);
        let popup = &state["popup"];
        println!("[{label}] monitor scale {scale}, popup scale {}, work {work:?}", popup["scale"]);
        assert!((popup["scale"].as_f64().unwrap() as f32 - scale).abs() < 0.01, "scale in state {} vs system {scale}", popup["scale"]);
        let win = rect_of(&state["window_rect"]);
        let margin = (16.0 * scale).round() as i32;
        assert_eq!(win.x + win.w as i32, work.x + work.w as i32 - margin, "{label}: right edge at the corner minus margin: {win:?} in {work:?}");
        assert_eq!(win.y + win.h as i32, work.y + work.h as i32 - margin, "{label}: bottom edge at the corner minus margin: {win:?} in {work:?}");
        let card = rect_of(&popup["card_rect"]);
        assert!(
            card.x >= win.x && card.y >= win.y && card.x + card.w as i32 <= win.x + win.w as i32 && card.y + card.h as i32 <= win.y + win.h as i32,
            "card {card:?} inside window {win:?}"
        );
        assert_eq!(card.x, win.x);
        assert_eq!(card.w as f32, (460.0 * scale).round(), "card width = max_width");
        let content = popup["content_height"].as_u64().unwrap() as u32;
        let card_h = popup["card_height"].as_u64().unwrap() as u32;
        let scrolls = popup["scrolls"].as_bool().unwrap();
        println!("[{label}] window {win:?} card {card:?} content {content}px card_h {card_h}px scrolls {scrolls} glass {}", popup["glass"]);
        let max_h = (520.0 * scale).round() as u32;
        if scrolls {
            assert!(content > card_h, "{label}: scrolls only when the content is taller than the card");
            assert!(card_h <= max_h + 1);
        } else {
            assert!(content <= card_h + 1, "{label}: fits without scrolling: content {content} card {card_h}");
        }
        seen.push((card_h, content, scrolls));
        assert_eq!(app.cli("hide")["ok"], true);
        app.wait_for("popup hidden", 5, |s| s["popup_visible"] == false);
    }
    assert!(!seen[0].2, "short text fits");
    assert!(seen[0].0 < seen[1].0, "the card grows with the text: {seen:?}");
    assert!(seen[2].2, "long text scrolls: {seen:?}");
    assert!(seen[1].0 < seen[2].0, "{seen:?}");
}

/// Mean luma and mean horizontal edge energy of a strip of a BGRA picture.
fn strip_stats(bgra: &[u8], width: usize, x0: usize, x1: usize, y0: usize, y1: usize) -> (f64, f64) {
    let luma = |x: usize, y: usize| {
        let i = (y * width + x) * 4;
        0.114 * f64::from(bgra[i]) + 0.587 * f64::from(bgra[i + 1]) + 0.299 * f64::from(bgra[i + 2])
    };
    let (mut sum, mut edge, mut n, mut ne) = (0.0, 0.0, 0usize, 0usize);
    for y in y0..y1 {
        for x in x0..x1 {
            sum += luma(x, y);
            n += 1;
            if x + 1 < x1 {
                edge += (luma(x + 1, y) - luma(x, y)).abs();
                ne += 1;
            }
        }
    }
    (sum / n as f64, edge / ne as f64)
}

#[test]
#[ignore = "needs the real desktop"]
fn h_glass_numbers() {
    preflight();
    let opacity = 0.6f64;
    let app = App::start_cfg(None, &format!("opacity = {opacity}"));
    // First run learns where the popup window lands.
    let (notepad, state) = show_translation(&app, "Glass probe sentence, first run.", "h1");
    let win = rect_of(&state["window_rect"]);
    assert_eq!(app.cli("hide")["ok"], true);
    app.wait_for("popup hidden", 5, |s| s["popup_visible"] == false);
    notepad.select_all();

    let pattern = Pattern::open(win);
    let before = WinSnapshot::capture_rect(win).expect("capture the pattern");
    press_hotkey(KEY_7);
    app.wait_for("phase shown", 30, |s| s["phase"] == "shown");
    let state = app.wait_for("popup visible", 5, |s| s["popup"]["shown"] == true);
    sleep(Duration::from_millis(500));
    let after = WinSnapshot::capture_rect(win).expect("capture the popup");
    let scale = state["popup"]["scale"].as_f64().unwrap();
    let card = rect_of(&state["popup"]["card_rect"]);
    // A text-free strip of the card: the bottom padding, inside the checkerboard half of the pattern.
    let y1 = (card.y + card.h as i32 - win.y - (4.0 * scale) as i32) as usize;
    let y0 = y1 - (6.0 * scale) as usize;
    let x0 = (card.x - win.x + (30.0 * scale) as i32) as usize;
    let x1 = (card.x - win.x + card.w as i32 - (30.0 * scale) as i32) as usize;
    let w = win.w as usize;
    let (raw_luma, raw_edge) = strip_stats(before.bgra(), w, x0, x1, y0, y1);
    let (luma, edge) = strip_stats(after.bgra(), w, x0, x1, y0, y1);
    let tint = 8.0;
    let expected = (1.0 - opacity) * raw_luma + opacity * tint;
    println!(
        "[glass] raw luma {raw_luma:.1}, edge {raw_edge:.2}; popup strip luma {luma:.1} (expected {expected:.1}), edge {edge:.2} ({:.1}% of raw)",
        100.0 * edge / raw_edge
    );
    assert!((luma - expected).abs() <= 6.0, "strip luma {luma:.1} vs expected {expected:.1}");
    assert!(edge < 0.12 * raw_edge, "edge energy {edge:.2} must stay under 12% of the raw pattern {raw_edge:.2}");
    let g = &state["popup"]["glass"];
    println!("[glass] capture {} ms, blur {} ms, frame {} ms, show {} ms", g["capture_ms"], g["blur_ms"], g["frame_ms"], g["show_ms"]);
    drop(pattern);
}

#[test]
#[ignore = "needs the real desktop"]
fn i_click_through() {
    preflight();
    let app = App::start(None);
    let (notepad, state) = show_translation(&app, "Click through probe sentence, please.", "i1");
    let win = rect_of(&state["window_rect"]);
    app.cli("hide");
    app.wait_for("popup hidden", 5, |s| s["popup_visible"] == false);
    notepad.select_all();
    let pattern = Pattern::open(win);
    press_hotkey(KEY_7);
    app.wait_for("phase shown", 30, |s| s["phase"] == "shown");
    let state = app.wait_for("popup visible", 5, |s| s["popup"]["shown"] == true);
    sleep(Duration::from_millis(300));
    let popup = HWND(state["popup"]["hwnd"].as_i64().unwrap() as isize as *mut _);
    let card = rect_of(&state["popup"]["card_rect"]);
    let at = |x: i32, y: i32| {
        // SAFETY: plain hit test.
        unsafe { WindowFromPoint(windows::Win32::Foundation::POINT { x, y }) }
    };
    let transparent = [
        (win.x + 6, win.y + 6),
        (win.x + win.w as i32 - 6, win.y + 6),
        (win.x + 10, card.y - 30),
        (win.x + win.w as i32 / 2, win.y + win.h as i32 - 6),
    ];
    for (x, y) in transparent {
        assert_eq!(at(x, y), pattern.hwnd, "transparent pixel ({x},{y}) must reach the window below");
    }
    let (cx, cy) = (card.x + card.w as i32 / 2, card.y + card.h as i32 / 2);
    assert_eq!(at(cx, cy), popup, "the card takes the pointer");
    println!("[click-through] transparent points hit the window below; the card at ({cx},{cy}) hits the popup");
    assert_eq!(foreground_window() as i64, raw(notepad.hwnd), "popup never takes focus");
    drop(pattern);
}

fn cpu_percent(app: &App, secs: u64) -> (f64, f64) {
    let a = app.state();
    let t = Instant::now();
    sleep(Duration::from_secs(secs));
    let b = app.state();
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    let d = b["process"]["cpu_ms"].as_f64().unwrap() - a["process"]["cpu_ms"].as_f64().unwrap();
    (100.0 * d / ms, b["process"]["private_mb"].as_f64().unwrap())
}

#[test]
#[ignore = "needs the real desktop"]
fn j_idle_cost() {
    preflight();
    let app = App::start(None);
    park_cursor();
    let (hidden_cpu, hidden_mb) = cpu_percent(&app, 5);
    let (notepad, _state) = show_translation(&app, "Idle cost probe sentence, please.", "j1");
    park_cursor();
    let (shown_cpu, shown_mb) = cpu_percent(&app, 5);
    app.cli("hide");
    app.wait_for("popup hidden", 5, |s| s["popup_visible"] == false);
    let (after_cpu, after_mb) = cpu_percent(&app, 5);
    println!(
        "[idle] hidden {hidden_cpu:.2}% / {hidden_mb:.1} MB; shown idle {shown_cpu:.2}% / {shown_mb:.1} MB; hidden again {after_cpu:.2}% / {after_mb:.1} MB"
    );
    assert!(hidden_cpu < 1.0 && shown_cpu < 1.0 && after_cpu < 1.0, "idle CPU {hidden_cpu:.2} / {shown_cpu:.2} / {after_cpu:.2}");
    drop(notepad);
}

#[test]
#[ignore = "needs the real desktop"]
fn k_reveal() {
    preflight();
    let app = App::start(None);
    let (_notepad, state) = show_translation(&app, "Reveal probe sentence, please.", "k1");
    let scale = state["popup"]["scale"].as_f64().unwrap();
    let card = rect_of(&state["popup"]["card_rect"]);
    assert!(state["popup"]["visible_groups"].as_array().unwrap().is_empty(), "groups start hidden: {}", state["popup"]);
    // The top band: just above the card, over the language group.
    let (x, y) = (card.x + (20.0 * scale) as i32, card.y - (20.0 * scale) as i32);
    let t = Instant::now();
    cursor_to(x, y);
    let revealed = app.wait_for("top group revealed", 3, |s| {
        s["popup"]["visible_groups"].as_array().is_some_and(|g| g.iter().any(|n| n == "lang"))
    });
    let took = t.elapsed();
    println!("[reveal] language group visible after {} ms (show dwell 150 + slide 220)", took.as_millis());
    assert!(took >= Duration::from_millis(150), "dwell must be respected, took {took:?}");
    assert!(!revealed["popup"]["visible_groups"].as_array().unwrap().iter().any(|n| n == "ask"), "only the hovered group opens");
    sleep(Duration::from_millis(400));
    shot_to(&app, "reveal-top");
    // Moving away hides it after the hide delay plus the slide.
    let t = Instant::now();
    park_cursor();
    sleep(Duration::from_millis(120));
    assert!(
        app.state()["popup"]["visible_groups"].as_array().unwrap().iter().any(|n| n == "lang"),
        "still visible during the hide delay"
    );
    app.wait_for("top group hidden", 3, |s| s["popup"]["visible_groups"].as_array().is_some_and(|g| g.is_empty()));
    println!("[reveal] group hidden {} ms after the cursor left (hide dwell 250 + slide 220)", t.elapsed().as_millis());
    assert!(t.elapsed() >= Duration::from_millis(250));
    app.cli("hide");
}

fn shot_to(app: &App, name: &str) {
    let path = PathBuf::from(r"c:\_src\nirukta\.ai\design\app-shots").join(format!("step5-{name}.png"));
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let reply = app.cli(&format!("shot {}", path.display()));
    assert_eq!(reply["ok"], true, "shot {name}: {reply}");
    println!("[shot] {}", path.display());
}

fn run_hotkey_to_shown(app: &App, key: u16) -> Value {
    park_cursor();
    press_hotkey(key);
    app.wait_for("phase shown", 40, |s| matches!(s["phase"].as_str(), Some("shown" | "error")));
    let s = app.wait_for("popup visible", 5, |s| s["popup"]["shown"] == true);
    sleep(Duration::from_millis(400));
    s
}

#[test]
#[ignore = "needs the real desktop"]
fn l_owner_shots() {
    preflight();
    let n = nonce();
    let corrected = "Yesterday I went to the shop to buy a new laptop. The seller recommended a model with a big discount, and I was interested in it right away.";
    let planted = "Yesterday I have gone to shop to buy a new laptop. The seller recomended a model with a big discount, and I was interested on it right away.";
    let pf_answer = format!(
        "[[corrected]]\n{corrected}\n[[changes]]\n1. have gone -> went: past simple is needed after yesterday\n2. shop -> the shop: a specific, known shop\n3. recomended -> recommended: spelling\n4. on -> in: interested in something\n"
    );
    let script = |chunk_delay_ms: u64| {
        let mut sc = Script { chunk_delay_ms, ..Script::default() };
        sc.answers.insert("proofread".into(), pf_answer.clone());
        sc
    };
    let app = App::start(Some(&pf_answer));

    // lookup
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_l1_{n}.txt"), "zawiadomienie");
    notepad.select_all();
    run_hotkey_to_shown(&app, KEY_7);
    shot_to(&app, "lookup");
    app.cli("hide");
    drop(notepad);

    // translate, streaming and done
    let text = "Nobody at the launch event mentioned the elephant in the room: the new model still needs a cloud connection for almost everything. Early reviewers say the on-device features feel like an afterthought.";
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_l2_{n}.txt"), text);
    notepad.select_all();
    app._mock.set_script(script(120));
    park_cursor();
    press_hotkey(KEY_7);
    app.wait_for("streaming", 30, |s| {
        s["phase"] == "streaming" && s["sections"].as_array().is_some_and(|a| a.iter().any(|x| x["markdown"].as_str().is_some_and(|m| m.chars().count() > 40)))
    });
    app.wait_for("popup visible", 5, |s| s["popup"]["shown"] == true);
    sleep(Duration::from_millis(100));
    shot_to(&app, "translate-streaming");
    app.wait_for("phase shown", 60, |s| s["phase"] == "shown");
    app._mock.set_script(script(5));
    sleep(Duration::from_millis(400));
    shot_to(&app, "translate-done");
    app.cli("hide");
    drop(notepad);

    // proofread
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_l3_{n}.txt"), planted);
    notepad.select_all();
    run_hotkey_to_shown(&app, KEY_9);
    shot_to(&app, "proofread");
    app.cli("hide");
    drop(notepad);

    // region (preset rect, no overlay)
    let reply = app.cli("region 300,200,640,300");
    assert_eq!(reply["ok"], true);
    app.wait_for("phase shown", 30, |s| matches!(s["phase"].as_str(), Some("shown" | "error")));
    app.wait_for("popup visible", 5, |s| s["popup"]["shown"] == true);
    sleep(Duration::from_millis(400));
    shot_to(&app, "region");
    app.cli("hide");

    // error: quota on every model
    app._mock.set_script(Script {
        rules: vec![nirukta_mock::Rule { model: None, key: None, mode: None, times: None, action: nirukta_mock::Action::RateDay }],
        ..Script::default()
    });
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_l4_{n}.txt"), text);
    notepad.select_all();
    let s = run_hotkey_to_shown(&app, KEY_7);
    assert_eq!(s["phase"], "error", "{s:#}");
    shot_to(&app, "error-quota");
    app.cli("hide");
    drop(notepad);
    drop(app);

    // bars always visible
    let app = App::start_cfg(None, "bars_always_visible = true");
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_l5_{n}.txt"), text);
    notepad.select_all();
    let s = run_hotkey_to_shown(&app, KEY_7);
    assert_eq!(s["popup"]["visible_groups"].as_array().unwrap().len(), 3, "{}", s["popup"]);
    shot_to(&app, "bars-always");
    app.cli("hide");
}

// ---------------------------------------------------------------- error states and hot reload

use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey};

const KEY_5: u16 = 0x35;
const KEY_6: u16 = 0x36;

/// Holds a global hotkey like another application would, until dropped.
struct Squatter {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Squatter {
    /// `Err` with the system's reason when the combination is not free.
    fn take(mods: HOT_KEY_MODIFIERS, vk: u16) -> Result<Squatter, String> {
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            // SAFETY: the hotkey belongs to this thread and is released on it.
            let res = unsafe { RegisterHotKey(None, 77, mods, u32::from(vk)) };
            let ok = res.is_ok();
            let _ = ready_tx.send(res.map_err(|e| e.message()));
            if ok {
                let _ = stop_rx.recv();
                // SAFETY: registered above on this thread.
                unsafe {
                    let _ = UnregisterHotKey(None, 77);
                }
            }
        });
        match ready_rx.recv_timeout(Duration::from_secs(3)).expect("hotkey thread") {
            Ok(()) => Ok(Squatter { stop: Some(stop_tx), thread: Some(thread) }),
            Err(e) => {
                let _ = thread.join();
                Err(e)
            }
        }
    }
}

impl Drop for Squatter {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Presses `key`; waits for the run to end and the popup (result or error) to be up.
fn trigger(app: &App, key: u16) -> Value {
    park_cursor();
    press_hotkey(key);
    app.wait_for("run ended", 40, |s| matches!(s["phase"].as_str(), Some("shown" | "error")));
    app.wait_for("popup visible", 5, |s| s["popup"]["shown"] == true);
    sleep(Duration::from_millis(250));
    app.state()
}

fn hide_and_wait(app: &App) {
    app.cli("hide");
    app.wait_for("popup hidden", 5, |s| s["popup_visible"] == false && s["phase"] == "idle");
}

fn rule_all(action: nirukta_mock::Action) -> Script {
    Script {
        rules: vec![nirukta_mock::Rule { model: None, key: None, mode: None, times: None, action }],
        ..Script::default()
    }
}

/// The state shows the failure kind, the words the popup displays and the button label.
fn assert_error_state(s: &Value, kind: &str, title: &str, button: &str) {
    assert_eq!(s["phase"], "error", "{s:#}");
    assert_eq!(s["last_error"], kind, "{s:#}");
    assert_eq!(s["popup"]["shown"], true, "the error must be visible in the popup");
    let view = &s["error_view"];
    assert_eq!(view["title"], title, "{s:#}");
    assert!(view["body"].as_str().is_some_and(|b| b.len() > 20), "error text missing: {view}");
    assert_eq!(view["button"], button, "{s:#}");
}

fn esc_tap() {
    input::key(VK_ESCAPE, false);
    sleep(Duration::from_millis(30));
    input::key(VK_ESCAPE, true);
}

#[test]
#[ignore = "needs the real desktop"]
fn m_error_quota_on_all_keys() {
    preflight();
    let app = App::start(None);
    app._mock.set_script(rule_all(nirukta_mock::Action::RateDay));
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_m_{}.txt", nonce()), "some text to translate");
    notepad.select_all();
    let s = trigger(&app, KEY_7);
    assert_error_state(&s, "quota_all_keys", "Daily limit reached on all models", "Open config");
    assert_eq!(s["foreground_now"].as_i64(), Some(raw(notepad.hwnd)), "focus stays in the host window");
    let tried = app._mock.requests();
    let models: std::collections::HashSet<&str> = tried.iter().map(|r| r.model.as_str()).collect();
    assert!(models.len() >= 2, "the whole model chain is tried: {tried:?}");
    assert_eq!(tried.len(), 2 * models.len(), "every key of every model is tried once: {tried:?}");
    hide_and_wait(&app);
}

#[test]
#[ignore = "needs the real desktop"]
fn n_error_network() {
    preflight();
    // 1. the engine endpoint points at a port nobody listens on
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    {
        let app = App::start_full(None, "", Some(&format!("http://127.0.0.1:{closed}")));
        let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_n1_{}.txt", nonce()), "some text to translate");
        notepad.select_all();
        let s = trigger(&app, KEY_7);
        assert_error_state(&s, "network", "No connection", "Try again");
        assert_eq!(s["foreground_now"].as_i64(), Some(raw(notepad.hwnd)));
        hide_and_wait(&app);
    }
    // 2. the server drops the connection
    let app = App::start(None);
    app._mock.set_script(rule_all(nirukta_mock::Action::Drop));
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_n2_{}.txt", nonce()), "some text to translate");
    notepad.select_all();
    let s = trigger(&app, KEY_7);
    assert_error_state(&s, "network", "No connection", "Try again");
    assert!(!app._mock.requests().is_empty(), "the request reached the mock before it dropped");
    hide_and_wait(&app);
}

#[test]
#[ignore = "needs the real desktop"]
fn o_error_no_selection() {
    preflight();
    let app = App::start(None);
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_o_{}.txt", nonce()), "text that nobody selects");
    // Caret to the end of the text: nothing is selected.
    input::key(VK_END, false);
    input::key(VK_END, true);
    sleep(Duration::from_millis(150));
    let sentinel = sentinel();
    app.clipboard.set_text(&sentinel).unwrap();
    let before = app.clipboard.snapshot().unwrap();

    let s = trigger(&app, KEY_7);
    assert_error_state(&s, "no_selection", "Nothing selected", "");
    assert_eq!(s["foreground_now"].as_i64(), Some(raw(notepad.hwnd)));
    assert!(s["last_text"].is_null(), "no text was read");
    assert!(app._mock.requests().is_empty(), "nothing is sent to the engine");
    let after = app.clipboard.snapshot().unwrap();
    assert_eq!(after.items, before.items, "the clipboard is restored after the empty copy");
    assert_eq!(after.unicode_bytes(), before.unicode_bytes());
    assert_eq!(notepad.text(), "text that nobody selects");
    hide_and_wait(&app);
}

#[test]
#[ignore = "needs the real desktop"]
fn p_error_unreadable_region() {
    preflight();
    let app = App::start(None);
    let reply = app.cli("region 300,300,4,4");
    assert_eq!(reply["ok"], true, "{reply}");
    app.wait_for("run ended", 20, |s| matches!(s["phase"].as_str(), Some("shown" | "error")));
    let s = app.wait_for("popup visible", 5, |s| s["popup"]["shown"] == true);
    assert_error_state(&s, "unreadable_region", "Cannot read the region", "Try again");
    assert_eq!(s["region_rect"]["w"], 4);
    assert!(app._mock.requests().is_empty(), "a 4x4 region is never sent");
    hide_and_wait(&app);
}

/// Whether the test process can take Esc as a global hotkey right now (nobody else holds it).
fn esc_is_free() -> bool {
    Squatter::take(MOD_NOREPEAT, VK_ESCAPE).is_ok()
}

#[test]
#[ignore = "needs the real desktop"]
fn q_esc_closes_the_popup() {
    preflight();
    let app = App::start(None);
    let s0 = app.state();
    assert_eq!(s0["hotkeys"]["esc_grabbed"], false, "Esc is not grabbed while no popup is up");
    assert!(esc_is_free(), "Esc must stay free for other apps while the popup is hidden");

    let text = format!("Esc test paragraph {}", nonce());
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_q_{}.txt", nonce()), &text);
    notepad.select_all();
    let s = trigger(&app, KEY_7);
    assert_eq!(s["phase"], "shown", "{s:#}");
    assert_eq!(s["hotkeys"]["esc_grabbed"], true, "Esc is grabbed while the popup is up");
    assert!(!esc_is_free(), "nirukta holds Esc while the popup is up");
    assert_eq!(foreground_window() as i64, raw(notepad.hwnd));

    esc_tap();
    let s = app.wait_for("closed by Esc", 5, |s| s["popup_visible"] == false && s["phase"] == "idle");
    assert_eq!(s["hotkeys"]["esc_grabbed"], false, "Esc is released after the popup closed");
    assert_eq!(s["foreground_now"].as_i64(), Some(raw(notepad.hwnd)), "focus stays in Notepad");
    assert!(esc_is_free(), "Esc is free again");

    // An error popup closes the same way.
    app._mock.set_script(rule_all(nirukta_mock::Action::RateDay));
    let s = trigger(&app, KEY_7);
    assert_eq!(s["phase"], "error");
    assert_eq!(s["hotkeys"]["esc_grabbed"], true);
    esc_tap();
    let s = app.wait_for("error closed by Esc", 5, |s| s["popup_visible"] == false && s["phase"] == "idle");
    assert_eq!(s["hotkeys"]["esc_grabbed"], false);
    assert_eq!(s["foreground_now"].as_i64(), Some(raw(notepad.hwnd)));
}

#[test]
#[ignore = "needs the real desktop"]
fn r_hot_reload_popup_and_engine() {
    preflight();
    let app = App::start(None);
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_r_{}.txt", nonce()), "Hot reload paragraph for the popup.");
    notepad.select_all();
    let (work, scale) = work_and_scale(notepad.hwnd);
    let margin = (16.0 * scale).round() as i32;

    let s = trigger(&app, KEY_7);
    let win = rect_of(&s["window_rect"]);
    assert_eq!(
        (win.x + win.w as i32, win.y + win.h as i32),
        (work.x + work.w as i32 - margin, work.y + work.h as i32 - margin),
        "starts bottom-right"
    );
    assert_eq!(s["engine"]["chain"].as_array().unwrap().len(), if e2e_provider() == "groq" { 2 } else { 3 });
    assert_eq!(s["engine"]["provider"], e2e_provider());
    hide_and_wait(&app);

    // Corner, size, opacity and the model chain change while the app runs.
    let g = app.generation();
    app.write_config(DEFAULT_KEYS, "corner = \"top-left\"\nmax_width = 300\nopacity = 0.4", "models = [\"model-a\", \"model-b\"]");
    let s = app.wait_applied(g);
    assert_eq!(s["popup_corner"], "top-left");
    assert_eq!(s["config_error"], Value::Null);
    assert_eq!(s["engine"]["chain"], json!(["model-a", "model-b"]), "the engine was rebuilt: {}", s["engine"]);
    assert_eq!(s["hotkeys"]["status"], "ok");

    app._mock.reset();
    let s = trigger(&app, KEY_7);
    assert_eq!(s["phase"], "shown", "{s:#}\n{}", app.log_tail());
    let win = rect_of(&s["window_rect"]);
    assert_eq!((win.x, win.y), (work.x + margin, work.y + margin), "next show is at the top-left corner: {win:?} in {work:?}");
    let card = rect_of(&s["popup"]["card_rect"]);
    assert_eq!(card.w as f32, (300.0 * scale).round(), "max_width applies on the next show");
    let opacity = s["popup"]["opacity"].as_f64().unwrap();
    assert!((opacity - 0.4).abs() < 0.001, "opacity applies on the next show: {opacity}");
    let reqs = app._mock.requests();
    assert!(!reqs.is_empty() && reqs.iter().all(|r| r.model == "model-a"), "requests use the new chain: {reqs:?}");
    hide_and_wait(&app);

    // A broken file changes nothing and is reported.
    let g = app.generation();
    std::fs::write(&app.config, "[popup\ncorner = = =").unwrap();
    let s = app.wait_for("config error", 10, |s| s["config_error"].is_string());
    assert_eq!(s["popup_corner"], "top-left");
    assert_eq!(s["config_generation"].as_u64(), Some(g), "a broken file is not applied");
    let s = trigger(&app, KEY_7);
    let win = rect_of(&s["window_rect"]);
    assert_eq!((win.x, win.y), (work.x + margin, work.y + margin), "the last good corner still applies");
    hide_and_wait(&app);

    // And a good file clears the error.
    app.write_config(DEFAULT_KEYS, "corner = \"bottom-left\"", "");
    let s = app.wait_applied(g);
    assert_eq!(s["config_error"], Value::Null);
    let s = trigger(&app, KEY_7);
    let win = rect_of(&s["window_rect"]);
    assert_eq!(win.x, work.x + margin, "bottom-left: {win:?}");
    assert_eq!(win.y + win.h as i32, work.y + work.h as i32 - margin);
    hide_and_wait(&app);
}

#[test]
#[ignore = "needs the real desktop"]
fn s_hot_reload_hotkeys() {
    preflight();
    let app = App::start(None);
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_s_{}.txt", nonce()), "Hot reload paragraph for the hotkeys.");
    notepad.select_all();
    let new_keys = ["Ctrl+Alt+Shift+6", DEFAULT_KEYS[1], DEFAULT_KEYS[2]];

    let s = trigger(&app, KEY_7);
    assert_eq!(s["phase"], "shown");
    hide_and_wait(&app);

    // translate moves to a free combination: the new one fires, the old one does not.
    let g = app.generation();
    app.write_config(new_keys, "", "");
    let s = app.wait_applied(g);
    assert_eq!(s["hotkeys"]["status"], "ok", "{}", s["hotkeys"]);
    assert_eq!(s["hotkeys"]["active"]["translate"], "Ctrl+Alt+Shift+6");
    assert_eq!(s["hotkeys"]["active"]["region"], "Ctrl+Alt+Shift+8", "unchanged hotkeys stay bound");
    let text_before = s["last_text"].clone();
    park_cursor();
    press_hotkey(KEY_7);
    sleep(Duration::from_millis(1200));
    let s = app.state();
    assert_eq!(s["phase"], "idle", "the old combination no longer fires: {s:#}");
    assert_eq!(s["popup_visible"], false);
    assert_eq!(s["last_text"], text_before);
    let s = trigger(&app, KEY_6);
    assert_eq!(s["phase"], "shown", "{s:#}\n{}", app.log_tail());
    hide_and_wait(&app);

    // A broken file keeps the last good hotkeys.
    std::fs::write(&app.config, "[hotkeys\ntranslate =").unwrap();
    let s = app.wait_for("config error", 10, |s| s["config_error"].is_string());
    assert_eq!(s["hotkeys"]["active"]["translate"], "Ctrl+Alt+Shift+6");
    let s = trigger(&app, KEY_6);
    assert_eq!(s["phase"], "shown", "the old hotkey still works after a broken file");
    hide_and_wait(&app);

    // A combination another application already holds: refused, the old one stays.
    let squat = Squatter::take(MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, KEY_5).expect("Ctrl+Alt+Shift+5 must be free");
    let clash = ["Ctrl+Alt+Shift+5", DEFAULT_KEYS[1], DEFAULT_KEYS[2]];
    let g = app.generation();
    app.write_config(clash, "", "");
    let s = app.wait_applied(g);
    assert_eq!(s["config_error"], Value::Null);
    let detail = s["hotkeys"]["detail"]["translate"].as_str().unwrap().to_string();
    assert_ne!(detail, "ok", "the clash is reported: {}", s["hotkeys"]);
    assert_eq!(s["hotkeys"]["detail"]["region"], "ok");
    assert_eq!(s["hotkeys"]["status"], "partial");
    assert_eq!(s["hotkeys"]["translate"], "Ctrl+Alt+Shift+5", "the config asks for the taken combination");
    assert_eq!(s["hotkeys"]["active"]["translate"], "Ctrl+Alt+Shift+6", "the old binding stays");
    let until = Instant::now() + Duration::from_secs(5);
    while !app.log_text().contains("cannot register the hotkey") && Instant::now() < until {
        sleep(Duration::from_millis(100));
    }
    let log = app.log_text();
    let line = log.lines().find(|l| l.contains("cannot register the hotkey")).unwrap_or_else(|| panic!("no clash line in the log:\n{}", app.log_tail()));
    println!("[log] {line}");
    let s = trigger(&app, KEY_6);
    assert_eq!(s["phase"], "shown", "the old binding still works: {s:#}");
    hide_and_wait(&app);

    // The other app lets go and the file is saved again: the new combination is taken.
    drop(squat);
    let g = app.generation();
    app.write_config(clash, "auto_hide_s = 0", "");
    let s = app.wait_applied(g);
    assert_eq!(s["hotkeys"]["status"], "ok", "{}", s["hotkeys"]);
    assert_eq!(s["hotkeys"]["active"]["translate"], "Ctrl+Alt+Shift+5");
    let s = trigger(&app, KEY_5);
    assert_eq!(s["phase"], "shown");
    hide_and_wait(&app);
}

// ---------------------------------------------------------------- follow-up, language, copy, pin (step 8)

use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY};

const VK_RETURN: u16 = 0x0D;

/// Types `text` into the focused window with unicode key events (layout independent).
fn type_text(text: &str) {
    for unit in text.encode_utf16() {
        for up in [false, true] {
            let flags = if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE };
            let input = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
            };
            // SAFETY: one fully initialized INPUT and its real size.
            unsafe {
                SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            }
            sleep(Duration::from_millis(8));
        }
    }
}

/// Resting rectangle of a popup widget from the state (physical screen px).
fn widget(state: &Value, name: &str) -> Rect {
    let v = &state["popup"]["widgets"][name];
    assert!(v.is_object(), "no widget `{name}` in the state: {}", state["popup"]);
    rect_of(v)
}

/// A real left click on the middle of `r`.
fn click_rect(r: Rect) {
    let (x, y) = (r.x + r.w as i32 / 2, r.y + r.h as i32 / 2);
    mouse_to(x, y);
    sleep(Duration::from_millis(60));
    mouse_button(true);
    mouse_button(false);
    sleep(Duration::from_millis(120));
}

fn key_tap(vk: u16) {
    input::key(vk, false);
    sleep(Duration::from_millis(30));
    input::key(vk, true);
    sleep(Duration::from_millis(60));
}

fn shot_named(app: &App, name: &str) {
    let path = PathBuf::from(r"c:\_src\nirukta\.ai\design\app-shots").join(format!("{name}.png"));
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let reply = app.cli(&format!("shot {}", path.display()));
    assert_eq!(reply["ok"], true, "shot {name}: {reply}");
    println!("[shot] {}", path.display());
}

const ALWAYS: &str = "bars_always_visible = true";

#[test]
#[ignore = "needs the real desktop"]
fn t_followup_thread_and_focus() {
    preflight();
    let app = App::start_cfg(None, ALWAYS);
    let text = "Follow-up probe sentence, please.";
    let (notepad, state) = show_translation(&app, text, "t1");
    assert_eq!(state["popup"]["layout"], "def");
    assert_eq!(state["thread"].as_array().unwrap().len(), 1, "{}", state["thread"]);
    assert_eq!(state["foreground_now"].as_i64(), Some(raw(notepad.hwnd)), "the popup must not take focus by itself");
    let before = app._mock.requests().len();

    // click into the field: the popup is activated and gets the keys
    click_rect(widget(&state, "followup"));
    let s = app.wait_for("field active", 5, |s| s["popup"]["field_active"] == true);
    assert_ne!(s["foreground_now"].as_i64(), Some(raw(notepad.hwnd)), "the popup must be in front while the field is used");
    let popup_hwnd = s["popup"]["hwnd"].as_i64().unwrap();
    assert_eq!(s["foreground_now"].as_i64(), Some(popup_hwnd), "the popup window is the foreground window");

    // Esc leaves the field and gives the focus back, the popup stays
    key_tap(VK_ESCAPE);
    let s = app.wait_for("field released", 5, |s| s["popup"]["field_active"] == false);
    assert_eq!(s["popup_visible"], true, "Esc in the field must not close the popup");
    let s = app.wait_for("notepad back in front", 5, |s| s["foreground_now"].as_i64() == Some(raw(notepad.hwnd)));
    assert_eq!(s["popup"]["shown"], true);

    // ask for real: click, type (unicode), Enter
    click_rect(widget(&s, "followup"));
    app.wait_for("field active again", 5, |s| s["popup"]["field_active"] == true);
    let question = "почему так? is it formal";
    type_text(question);
    sleep(Duration::from_millis(150));
    key_tap(VK_RETURN);
    let s = app.wait_for("follow-up answered", 30, |s| {
        s["phase"] == "shown" && s["thread"].as_array().is_some_and(|t| t.len() == 2 && t[1]["done"] == true)
    });
    let thread = s["thread"].as_array().unwrap();
    assert_eq!(thread[0]["question"].as_str().map(str::trim), Some(text));
    assert_eq!(thread[1]["question"], question, "the typed text arrived intact: {thread:?}");
    assert!(thread[1]["answer"].as_str().unwrap().contains(question), "the mock echoes the question: {thread:?}");
    let reqs = app._mock.requests();
    assert_eq!(reqs.len(), before + 1, "exactly one more request");
    let last = reqs.last().unwrap();
    assert_eq!(last.contents, 3, "the earlier turn (question + answer) travels with the follow-up");
    assert_eq!(last.user_text.as_deref(), Some(question));
    assert!(last.system.contains("continues the conversation"), "{}", last.system);
    assert_eq!(s["sections"].as_array().unwrap().iter().filter(|x| x["name"] == "translation").count(), 1, "the first answer stays as it was");
    assert_eq!(s["popup"]["shown"], true);

    // after sending, the keyboard is back in Notepad
    let s = app.wait_for("notepad in front after sending", 5, |s| s["foreground_now"].as_i64() == Some(raw(notepad.hwnd)));
    assert_eq!(s["popup"]["field_active"], false);
    sleep(Duration::from_millis(300));
    shot_named(&app, "step8-thread");
    app.cli("hide");
}

#[test]
#[ignore = "needs the real desktop"]
fn u_language_menu_switch() {
    preflight();
    let app = App::start_cfg(None, ALWAYS);
    let (_notepad, state) = show_translation(&app, "Language probe sentence, please.", "u1");
    assert_eq!(state["target_lang"], "ru");
    let before = app._mock.requests().len();
    let first = app._mock.requests().last().cloned().unwrap();
    assert!(first.system.contains("Russian (ru)"), "{}", first.system);

    click_rect(widget(&state, "lang"));
    let s = app.wait_for("menu open", 5, |s| s["popup"]["menu_open"] == true);
    let items = &s["popup"]["menu_items"];
    for code in ["RU", "EN", "PL", "UK", "DE"] {
        assert!(items[code].is_object(), "menu lacks {code}: {items}");
    }
    // the menu lies inside the popup window
    let win = rect_of(&s["window_rect"]);
    for code in ["RU", "EN", "PL", "UK", "DE"] {
        let r = rect_of(&items[code]);
        assert!(
            r.x >= win.x && r.y >= win.y && r.x + r.w as i32 <= win.x + win.w as i32 && r.y + r.h as i32 <= win.y + win.h as i32,
            "{code} {r:?} outside {win:?}"
        );
    }
    sleep(Duration::from_millis(250));
    shot_named(&app, "step8-lang-menu");
    click_rect(rect_of(&items["PL"]));
    let s = app.wait_for("new target answered", 30, |s| {
        s["target_lang"] == "pl" && s["phase"] == "shown" && s["popup"]["menu_open"] == false
    });
    assert_eq!(s["thread"].as_array().unwrap().len(), 1);
    let reqs = app._mock.requests();
    assert_eq!(reqs.len(), before + 1, "one new request");
    let last = reqs.last().unwrap();
    assert!(last.system.contains("Polish (pl)"), "{}", last.system);
    assert_eq!(last.contents, 1, "the input is asked again, without a thread");
    assert_eq!(last.user_text.as_deref(), Some("Language probe sentence, please."));
    assert_eq!(s["popup"]["shown"], true);

    // an outside click closes an open menu without choosing
    sleep(Duration::from_millis(300));
    let s = app.state();
    click_rect(widget(&s, "lang"));
    app.wait_for("menu open again", 5, |s| s["popup"]["menu_open"] == true);
    let card = rect_of(&s["popup"]["card_rect"]);
    click_rect(Rect { x: card.x + card.w as i32 - 40, y: card.y + 20, w: 4, h: 4 });
    app.wait_for("menu closed", 5, |s| s["popup"]["menu_open"] == false);
    assert_eq!(app.state()["target_lang"], "pl");
    assert_eq!(app._mock.requests().len(), before + 1, "closing the menu asks nothing");
    app.cli("hide");
}

#[test]
#[ignore = "needs the real desktop"]
fn v_copy_puts_the_answer_on_the_clipboard() {
    preflight();
    let app = App::start_cfg(None, ALWAYS);
    let text = "Copy probe sentence, please.";
    let (_notepad, state) = show_translation(&app, text, "v1");
    let sentinel = sentinel();
    app.clipboard.set_text(&sentinel).unwrap();
    click_rect(widget(&state, "copy"));
    let want = format!("Перевод: {text}");
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if app.clipboard.get_text().unwrap().as_deref() == Some(want.as_str()) {
            break;
        }
        assert!(Instant::now() < until, "clipboard holds {:?}, wanted {want:?}", app.clipboard.get_text());
        sleep(Duration::from_millis(50));
    }
    let s = app.state();
    assert_eq!(s["popup"]["copied"], true, "the button shows the check mark");
    // an explicit copy is an ordinary copy: it is in the history, unlike our internal writes
    sleep(Duration::from_millis(1500));
    assert!(history().iter().any(|t| t == &want), "the copied answer is missing from the clipboard history");
    sleep(Duration::from_millis(1200));
    assert_eq!(app.state()["popup"]["copied"], false, "the check mark goes away");
    app.cli("hide");
}

#[test]
#[ignore = "needs the real desktop"]
fn w_pin_blocks_auto_hide() {
    preflight();
    let app = App::start_cfg(None, "bars_always_visible = true\nauto_hide_s = 2");
    // unpinned: hidden about 2 s after the answer
    let (notepad, state) = show_translation(&app, "Pin probe one, please.", "w1");
    assert_eq!(state["popup"]["pinned"], false);
    app.wait_for("unpinned popup hides", 8, |s| s["popup_visible"] == false);
    drop(notepad);

    // pinned: still there after 4 s
    let (notepad, state) = show_translation(&app, "Pin probe two, please.", "w2");
    click_rect(widget(&state, "pin"));
    let s = app.wait_for("pinned", 5, |s| s["popup"]["pinned"] == true && s["pinned"] == true);
    assert_eq!(s["popup_visible"], true);
    sleep(Duration::from_secs(4));
    let s = app.state();
    assert_eq!(s["popup_visible"], true, "a pinned popup ignores auto_hide_s: {s:#}");
    assert_eq!(s["phase"], "shown");
    shot_named(&app, "step8-pinned");
    // unpin: the countdown starts again
    click_rect(widget(&s, "pin"));
    app.wait_for("unpinned", 5, |s| s["popup"]["pinned"] == false);
    app.wait_for("hides after unpin", 8, |s| s["popup_visible"] == false);
    drop(notepad);

    // Esc still closes a pinned popup
    let (_notepad, state) = show_translation(&app, "Pin probe three, please.", "w3");
    click_rect(widget(&state, "pin"));
    app.wait_for("pinned again", 5, |s| s["popup"]["pinned"] == true);
    esc_tap();
    app.wait_for("Esc closes it", 5, |s| s["popup_visible"] == false);
}

#[test]
#[ignore = "needs the real desktop"]
fn x_pipe_commands() {
    preflight();
    let app = App::start_cfg(None, "bars_always_visible = true\nauto_hide_s = 3");
    let text = "Pipe probe sentence, please.";
    let (_notepad, _state) = show_translation(&app, text, "x1");
    assert_eq!(app.cli("pin on")["ok"], true);
    let s = app.wait_for("pinned by command", 5, |s| s["popup"]["pinned"] == true);
    assert_eq!(s["pinned"], true);
    assert_eq!(app.cli("pin off")["ok"], true);
    assert_eq!(app.cli("pin maybe")["ok"], false);

    let sentinel = sentinel();
    app.clipboard.set_text(&sentinel).unwrap();
    assert_eq!(app.cli("copy")["ok"], true);
    assert_eq!(app.clipboard.get_text().unwrap().as_deref(), Some(format!("Перевод: {text}").as_str()));

    assert_eq!(app.cli("followup what about this one")["ok"], true);
    let s = app.wait_for("follow-up by command", 30, |s| s["thread"].as_array().is_some_and(|t| t.len() == 2 && t[1]["done"] == true));
    assert_eq!(s["thread"][1]["question"], "what about this one");
    assert_eq!(app.cli("followup")["ok"], false, "an empty question is refused");

    assert_eq!(app.cli("lang de")["ok"], true);
    let s = app.wait_for("language by command", 30, |s| s["target_lang"] == "de" && s["phase"] == "shown" && s["thread"].as_array().is_some_and(|t| t.len() == 1));
    assert_eq!(s["popup"]["shown"], true);
    assert!(app._mock.requests().last().unwrap().system.contains("German (de)"));
    app.cli("hide");
    assert_eq!(app.cli("followup anything")["ok"], false, "no answer, nothing to ask about");
}

// ---------------------------------------------------------------- layout presets (step 9)

/// Edge each group must be on, per preset: language, actions, follow-up.
const PRESET_EDGES: [(&str, [&str; 3]); 4] = [
    ("def", ["top", "top", "bottom"]),
    ("left", ["left", "left", "bottom"]),
    ("right", ["right", "right", "bottom"]),
    ("allright", ["right", "right", "right"]),
];

/// Asserts a group rectangle lies on `edge` of the card (physical px).
fn assert_on_edge(name: &str, edge: &str, r: Rect, card: Rect) {
    let (rx, ry, rr, rb) = (r.x, r.y, r.x + r.w as i32, r.y + r.h as i32);
    let (cx, cy, cr, cb) = (card.x, card.y, card.x + card.w as i32, card.y + card.h as i32);
    let ok = match edge {
        "top" => rb <= cy && rx >= cx - 1 && rr <= cr + 1,
        "bottom" => ry >= cb && rx >= cx - 1 && rr <= cr + 1,
        "left" => rr <= cx && ry >= cy - 1 && rb <= cb + 1,
        "right" => rx >= cr && ry >= cy - 1 && rb <= cb + 1,
        other => panic!("unknown edge {other}"),
    };
    assert!(ok, "{name}: {r:?} is not on the {edge} edge of the card {card:?}");
}

#[test]
#[ignore = "needs the real desktop"]
fn y_layout_presets() {
    preflight();
    for (preset, edges) in PRESET_EDGES {
        let app = App::start_cfg(None, &format!("layout = \"{preset}\"\n{ALWAYS}"));
        let text = "Layout probe sentence, please. It has a few more words to make the card taller than the minimum.";
        let (_notepad, state) = show_translation(&app, text, &format!("y_{preset}"));
        let popup = &state["popup"];
        assert_eq!(popup["layout"], preset, "{popup}");
        let card = rect_of(&popup["card_rect"]);
        let win = rect_of(&state["window_rect"]);
        let scale = popup["scale"].as_f64().unwrap();
        for (name, want) in ["lang", "actions", "ask"].into_iter().zip(edges) {
            let g = &popup["group_rects"][name];
            assert_eq!(g["edge"], want, "{preset}: {name} edge: {}", popup["group_rects"]);
            let r = rect_of(g);
            assert_on_edge(&format!("{preset}/{name}"), want, r, card);
            assert!(
                r.x >= win.x - 2 && r.y >= win.y - 2 && r.x + r.w as i32 <= win.x + win.w as i32 + 2 && r.y + r.h as i32 <= win.y + win.h as i32 + 2,
                "{preset}/{name} {r:?} outside the window {win:?}"
            );
        }
        // side groups use their column form: the language button is a square, 28 logical px
        if edges[0] != "top" {
            let lang = widget(&state, "lang");
            assert_eq!(lang.w, lang.h, "{preset}: square language button {lang:?}");
            assert_eq!(lang.w as f64, (28.0 * scale).round());
        }
        let shown: Vec<&str> = popup["visible_groups"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert_eq!(shown, ["lang", "actions", "ask"], "{preset}: bars always visible");
        // the window holds the card and the columns; the card keeps its width
        assert_eq!(card.w as f64, (460.0 * scale).round(), "{preset}: card width");
        if preset != "def" {
            assert!(win.w > card.w, "{preset}: the window is wider than the card");
        }
        sleep(Duration::from_millis(300));
        shot_named(&app, &format!("step9-{preset}"));

        if preset == "allright" {
            // the follow-up row opens from the button of the column
            let ask = widget(&state, "ask");
            click_rect(ask);
            let s = app.wait_for("ask row open", 5, |s| s["popup"]["ask_open"] == true);
            let f = widget(&s, "followup");
            let card_now = rect_of(&s["popup"]["card_rect"]);
            assert!(f.y >= card_now.y + card_now.h as i32, "the row lies below the card: {f:?} {card_now:?}");
            assert!(card_now.y + (card_now.h as i32) < card.y + card.h as i32, "the card made room: {card_now:?} vs {card:?}");
            let s = app.wait_for("field takes the keyboard", 5, |s| s["popup"]["field_active"] == true);
            assert_eq!(s["foreground_now"], s["popup"]["hwnd"]);
            sleep(Duration::from_millis(300));
            shot_named(&app, "step9-allright-ask");
            key_tap(VK_ESCAPE);
            app.wait_for("field released", 5, |s| s["popup"]["field_active"] == false);
            // the button closes the row again
            click_rect(widget(&app.state(), "ask"));
            app.wait_for("ask row closed", 5, |s| s["popup"]["ask_open"] == false);
        }
        app.cli("hide");
        app.wait_for("hidden", 5, |s| s["popup_visible"] == false);
    }
}

#[test]
#[ignore = "needs the real desktop"]
fn z_side_group_reveal() {
    preflight();
    let app = App::start_cfg(None, "layout = \"left\"");
    let (_notepad, state) = show_translation(&app, "Side reveal probe sentence, please. A bit longer than before.", "z1");
    let popup = &state["popup"];
    assert!(popup["visible_groups"].as_array().unwrap().is_empty(), "groups start hidden: {popup}");
    let lang = rect_of(&popup["group_rects"]["lang"]);
    // the band beside the card, over the language group
    let (x, y) = (lang.x + lang.w as i32 / 2, lang.y + lang.h as i32 / 2);
    let t = Instant::now();
    cursor_to(x, y);
    let s = app.wait_for("side group revealed", 3, |s| {
        s["popup"]["visible_groups"].as_array().is_some_and(|g| g.iter().any(|n| n == "lang"))
    });
    println!("[reveal-side] language group visible after {} ms", t.elapsed().as_millis());
    assert!(t.elapsed() >= Duration::from_millis(150), "the dwell is respected");
    let groups = s["popup"]["visible_groups"].as_array().unwrap();
    assert!(!groups.iter().any(|n| n == "actions" || n == "ask"), "only the hovered group opens: {groups:?}");
    sleep(Duration::from_millis(350));
    // a click on the revealed square opens the menu inside the window
    let lang_btn = widget(&app.state(), "lang");
    click_rect(lang_btn);
    let s = app.wait_for("menu open", 5, |s| s["popup"]["menu_open"] == true);
    let win = rect_of(&s["window_rect"]);
    let item = rect_of(&s["popup"]["menu_items"]["EN"]);
    assert!(item.x >= win.x && item.x + item.w as i32 <= win.x + win.w as i32, "menu inside the window: {item:?} {win:?}");
    let card = rect_of(&s["popup"]["card_rect"]);
    assert!(item.x >= card.x, "the left dock's menu flies out over the card: {item:?} {card:?}");
    shot_named(&app, "step9-left-menu");
    key_tap(VK_ESCAPE);
    app.wait_for("Esc closes the menu first", 5, |s| s["popup"]["menu_open"] == false);
    assert_eq!(app.state()["popup_visible"], true, "the popup stays");
    park_cursor();
    app.wait_for("side group hidden", 3, |s| s["popup"]["visible_groups"].as_array().is_some_and(|g| g.is_empty()));
    app.cli("hide");
}

// ---------------------------------------------------------------- live Gemini run

/// Runs each mode once against the real Gemini endpoint with the default model chain.
/// Needs `NIRUKTA_LIVE_KEYS` (path of the keys JSON file); without it the test does nothing.
/// `NIRUKTA_LIVE_OUT` is the JSON file that receives the per-call record, `NIRUKTA_LIVE_SHOTS`
/// the directory for the `live-<mode>.png` screenshots.
#[test]
#[ignore = "needs the real desktop and real Gemini keys"]
fn zz_live_gemini() {
    let Some(keys) = std::env::var_os("NIRUKTA_LIVE_KEYS") else {
        println!("NIRUKTA_LIVE_KEYS is not set: live run skipped");
        return;
    };
    let out_path = PathBuf::from(std::env::var_os("NIRUKTA_LIVE_OUT").unwrap_or_else(|| "live-results.json".into()));
    let shots = PathBuf::from(std::env::var_os("NIRUKTA_LIVE_SHOTS").unwrap_or_else(|| ".".into()));
    let _ = std::fs::create_dir_all(&shots);
    preflight();

    // `NIRUKTA_LIVE_PROVIDER` = groq | gemini (default gemini).
    let provider = std::env::var("NIRUKTA_LIVE_PROVIDER").unwrap_or_else(|_| "gemini".into());
    let app = App::start(None);
    let live = format!(
        "[hotkeys]\ntranslate = \"{}\"\nregion = \"{}\"\nproofread = \"{}\"\n\n[engine]\nprovider = \"{provider}\"\n\n[{provider}]\nkeys_file = '{}'\n\n[log]\nlevel = \"debug\"\n",
        DEFAULT_KEYS[0],
        DEFAULT_KEYS[1],
        DEFAULT_KEYS[2],
        PathBuf::from(&keys).display()
    );
    let generation = app.generation();
    std::fs::write(&app.config, live).unwrap();
    let state = app.wait_applied(generation);
    assert!(state["engine"]["keys"].as_u64().unwrap_or(0) > 0, "no keys loaded: {}", state["engine"]);

    let mut records: Vec<Value> = vec![];
    let mut log_seen = 0usize;
    let usage = |s: &Value| -> std::collections::BTreeMap<String, u64> {
        s["engine"]["models"]
            .as_object()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v["requests"].as_u64().unwrap_or(0))).collect())
            .unwrap_or_default()
    };

    // Follows one call from the outside; `want_turns` > 1 waits for a follow-up turn.
    let mut follow = |app: &App, label: &str, shot: &str, t0: Instant, records: &mut Vec<Value>, want_turns: usize, base: &Value| {
        let before = usage(base);
        let (mut visible, mut first, mut done) = (None, None, None);
        let until = Instant::now() + Duration::from_secs(90);
        while Instant::now() < until {
            let s = app.try_cli("state").unwrap_or(Value::Null);
            let at = t0.elapsed().as_millis() as u64;
            if visible.is_none() && s["popup_visible"] == true {
                visible = Some(at);
            }
            let has_text = s["sections"].as_array().is_some_and(|a| a.iter().any(|x| x["markdown"].as_str().is_some_and(|m| !m.trim().is_empty())));
            if first.is_none() && has_text {
                first = Some(at);
            }
            let finished = if want_turns > 1 {
                s["thread"].as_array().is_some_and(|t| t.len() == want_turns && t[want_turns - 1]["done"] == true)
            } else {
                s["phase"] == "shown"
            };
            if finished || s["phase"] == "error" {
                done = Some(at);
                break;
            }
            sleep(Duration::from_millis(25));
        }
        sleep(Duration::from_millis(500));
        let s = app.state();
        shot_to_dir(app, &shots, shot);
        let after = usage(&s);
        let used: Vec<String> = after
            .iter()
            .filter(|(m, n)| **n > before.get(*m).copied().unwrap_or(0))
            .map(|(m, n)| format!("{m} +{}", n - before.get(m).copied().unwrap_or(0)))
            .collect();
        let log = app.log_text();
        let lines: Vec<&str> = log.lines().collect();
        let notes: Vec<String> = lines
            .iter()
            .skip(log_seen)
            .filter(|l| l.contains("attempt failed") || l.contains("stream cut") || l.contains("run failed"))
            .map(|l| l.to_string())
            .collect();
        log_seen = lines.len();
        let sections: Vec<Value> = s["sections"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|x| json!({"name": x["name"], "text": x["markdown"].as_str().unwrap_or("").chars().take(300).collect::<String>()}))
            .collect();
        let rec = json!({
            "call": label, "models_used": used, "popup_visible_ms": visible, "first_text_ms": first, "total_ms": done,
            "app_selection_ms": s["selection_ms"], "app_first_delta_ms": s["first_delta_ms"], "app_shown_ms": s["shown_ms"],
            "phase": s["phase"], "error": s["last_error"], "error_detail": s["error_detail"], "sections": sections,
            "thread": s["thread"], "notes": notes, "last_text": s["last_text"],
        });
        println!("[live] {rec:#}");
        records.push(rec);
        std::fs::write(&out_path, serde_json::to_string_pretty(&records).unwrap()).unwrap();
        s
    };

    // 1. translate a phrase in Notepad
    let phrase = "It is raining cats and dogs, so we will have to put off the picnic until further notice.";
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_live_{}.txt", nonce()), phrase);
    notepad.select_all();
    park_cursor();
    let base = app.state();
    let t0 = press_hotkey(KEY_7);
    follow(&app, "translate (Notepad phrase)", "live-translate", t0, &mut records, 1, &base);

    // 2. follow-up question on that answer
    let base = app.state();
    let t0 = Instant::now();
    let reply = app.cli("followup is the phrase put off formal or casual, and what else could replace it");
    println!("[live] followup reply {reply}");
    follow(&app, "follow-up", "live-followup", t0, &mut records, 2, &base);
    app.cli("hide");
    app.wait_for("hidden", 5, |s| s["popup_visible"] == false);
    drop(notepad);
    sleep(Duration::from_secs(12));

    // 3. lookup of one word in Edge
    let edge = Edge::open("ephemeral");
    park_cursor();
    let base = app.state();
    let t0 = press_hotkey(KEY_7);
    follow(&app, "lookup (Edge word)", "live-lookup", t0, &mut records, 1, &base);
    app.cli("hide");
    app.wait_for("hidden", 5, |s| s["popup_visible"] == false);
    drop(edge);
    sleep(Duration::from_secs(12));

    // 4. proofread with planted errors, then Replace
    let planted = "Ths is a tset sentense with sevral mistkaes, and i dont no why it happen.";
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_live_p_{}.txt", nonce()), planted);
    notepad.select_all();
    park_cursor();
    let base = app.state();
    let t0 = press_hotkey(KEY_9);
    follow(&app, "proofread (planted errors)", "live-proofread", t0, &mut records, 1, &base);
    let t1 = Instant::now();
    let reply = app.cli("replace");
    sleep(Duration::from_millis(500));
    let rec = json!({"call": "replace", "reply": reply, "replace_ms": t1.elapsed().as_millis() as u64, "notepad_before": planted, "notepad_after": notepad.text()});
    println!("[live] {rec:#}");
    records.push(rec);
    std::fs::write(&out_path, serde_json::to_string_pretty(&records).unwrap()).unwrap();
    drop(notepad);
    sleep(Duration::from_secs(12));

    // 5. region over a window with readable English text
    let text = "The committee met on Tuesday to discuss the new transport plan.\r\nSeveral members argued that the proposed bus lanes would reduce traffic,\r\nwhile others feared that shops along the road would lose customers.\r\nA final decision was postponed until the autumn session.\r\n";
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_live_r_{}.txt", nonce()), text);
    let mut wr = RECT::default();
    // SAFETY: reads the rectangle of our own Notepad window.
    unsafe {
        let _ = GetWindowRect(notepad.hwnd, &mut wr);
    }
    mouse_to(wr.left + 200, wr.top + 120);
    sleep(Duration::from_millis(150));
    let base = app.state();
    let t0 = press_hotkey(KEY_8);
    app.wait_for("overlay", 10, |s| s["phase"] == "reading");
    sleep(Duration::from_millis(300));
    let (x0, y0) = (wr.left + 10, wr.top + 70);
    let (x1, y1) = (wr.left + (wr.right - wr.left - 10).min(760), wr.top + 70 + 130);
    mouse_to(x0, y0);
    mouse_button(true);
    for step in 1..=10 {
        mouse_to(x0 + (x1 - x0) * step / 10, y0 + (y1 - y0) * step / 10);
    }
    sleep(Duration::from_millis(50));
    mouse_button(false);
    follow(&app, "region (Notepad text)", "live-region", t0, &mut records, 1, &base);
    app.cli("hide");
    drop(notepad);
}

fn shot_to_dir(app: &App, dir: &Path, name: &str) {
    let path = dir.join(format!("{name}.png"));
    let reply = app.cli(&format!("shot {}", path.display()));
    println!("[shot] {} {reply}", path.display());
}

// ---------------------------------------------------------------- settings window (step 16)

fn settings_of(app: &App) -> Value {
    app.state()["settings"].clone()
}

fn sw(s: &Value, name: &str) -> Rect {
    let v = &s["widgets"][name];
    assert!(v.is_object(), "no settings widget `{name}`: {}", s["widgets"]);
    rect_of(v)
}

fn config_text(app: &App) -> String {
    std::fs::read_to_string(&app.config).unwrap_or_default()
}

fn wait_config(app: &App, what: &str, has: &str) -> String {
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        let t = config_text(app);
        if t.contains(has) {
            return t;
        }
        assert!(Instant::now() < until, "config never got {what} (`{has}`):\n{t}");
        sleep(Duration::from_millis(60));
    }
}

fn wait_settings(app: &App, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    app.wait_for(what, 8, |s| done(&s["settings"]));
    settings_of(app)
}

fn open_settings(app: &App) -> Value {
    assert_eq!(app.cli("settings open")["ok"], true);
    let s = wait_settings(app, "settings open", |s| s["open"] == true);
    let hwnd = HWND(s["hwnd"].as_i64().unwrap() as isize as *mut _);
    focus(hwnd);
    settings_of(app)
}

fn focus_settings(app: &App) {
    let s = settings_of(app);
    focus(HWND(s["hwnd"].as_i64().unwrap() as isize as *mut _));
}

fn page_to(app: &App, page: &str) -> Value {
    let s = settings_of(app);
    if s["page"] != page {
        click_rect(sw(&s, &format!("nav.{page}")));
    }
    wait_settings(app, "page", |s| s["page"] == page)
}

fn shot_settings(app: &App, name: &str) {
    let path = PathBuf::from(r"c:\_src\nirukta\.ai\design\app-shots").join(format!("{name}.png"));
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let reply = app.cli(&format!("settings shot {}", path.display()));
    assert_eq!(reply["ok"], true, "settings shot {name}: {reply}");
    println!("[shot] {}", path.display());
}

/// Drags the thumb of slider `id` to display value `to` (a value outside the hard range drags past the track end).
fn drag_slider(app: &App, id: &str, to: f32) {
    let s = settings_of(app);
    let spec = nirukta_core::settings::slider(id).unwrap();
    let r = sw(&s, &format!("slider.{id}"));
    let x_of = |v: f32| r.x + ((v - spec.min) / (spec.max - spec.min) * r.w as f32).round() as i32;
    let y = r.y + r.h as i32 / 2;
    let now = s["values"][id].as_f64().unwrap() as f32;
    mouse_to(x_of(now), y);
    sleep(Duration::from_millis(60));
    mouse_button(true);
    let (a, b) = (x_of(now), x_of(to));
    for i in 1..=6 {
        mouse_to(a + (b - a) * i / 6, y);
    }
    sleep(Duration::from_millis(40));
    mouse_button(false);
    sleep(Duration::from_millis(100));
}

#[test]
#[ignore = "needs the real desktop"]
fn za_settings_popup_page() {
    preflight();
    let app = App::start(None);
    // The user's comments and a key nirukta does not know must survive every save.
    let seeded = format!("# my own note\n{}", config_text(&app).replace("[popup]\n", "[popup]\nfuture_key = 7  # keep me\n"));
    let g = app.generation();
    std::fs::write(&app.config, seeded).unwrap();
    app.wait_applied(g);

    let mb0 = app.state()["process"]["private_mb"].as_f64().unwrap();
    let s = open_settings(&app);
    assert_eq!(s["page"], "hotkeys");
    assert!(s["hwnd"].as_i64().unwrap() != 0);
    sleep(Duration::from_millis(500));
    let mb1 = app.state()["process"]["private_mb"].as_f64().unwrap();
    shot_settings(&app, "step16-settings-hotkeys");

    // Popup page: opacity down, inside and outside the recommended range.
    let s = page_to(&app, "popup");
    assert_eq!(s["values"]["opacity"], 68.0);
    shot_settings(&app, "step16-settings-popup");
    drag_slider(&app, "opacity", 40.0);
    let text = wait_config(&app, "opacity 0.4", "opacity = 0.4");
    assert!(text.starts_with("# my own note"), "comment kept:\n{text}");
    assert!(text.contains("future_key = 7  # keep me"), "unknown key and its comment kept:\n{text}");
    assert_eq!(settings_of(&app)["values"]["opacity"], 40.0);

    // The width goes far beyond the recommended range, then down to the floor.
    drag_slider(&app, "width", 1000.0);
    wait_config(&app, "max_width 1000", "max_width = 1000");
    let v = settings_of(&app)["values"]["width"].as_f64().unwrap();
    assert!(v > 640.0, "value beyond the recommended range is allowed: {v}");
    shot_settings(&app, "step16-settings-popup-wide");
    drag_slider(&app, "width", 0.0);
    wait_config(&app, "max_width 200", "max_width = 200");
    assert_eq!(settings_of(&app)["values"]["width"], 200.0, "the floor holds");
    drag_slider(&app, "width", 380.0);
    wait_config(&app, "max_width 380", "max_width = 380");

    // Corner, bars and layout.
    let s = settings_of(&app);
    click_rect(sw(&s, "corner.tl"));
    wait_config(&app, "top-left", "corner = \"top-left\"");
    click_rect(sw(&settings_of(&app), "bars"));
    wait_config(&app, "bars on", "bars_always_visible = true");
    wait_settings(&app, "bars shown", |s| s["bars"] == true && s["corner"] == "top-left");
    click_rect(sw(&settings_of(&app), "layout.right"));
    wait_config(&app, "layout right", "layout = \"right\"");
    shot_settings(&app, "step16-settings-popup-changed");

    // Motion page.
    page_to(&app, "motion");
    drag_slider(&app, "anim", 200.0);
    wait_config(&app, "anim 200", "anim_ms = 200");
    drag_slider(&app, "autohide", 0.0);
    shot_settings(&app, "step16-settings-motion");

    // The next popup uses the saved values.
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_za_{}.txt", nonce()), "Settings drive the popup.");
    notepad.select_all();
    let (work, scale) = work_and_scale(notepad.hwnd);
    sleep(Duration::from_millis(500));
    let s = trigger(&app, KEY_7);
    assert_eq!(s["phase"], "shown", "{s:#}\n{}", app.log_tail());
    let opacity = s["popup"]["opacity"].as_f64().unwrap();
    assert!((opacity - 0.4).abs() < 0.001, "opacity from the slider: {opacity}");
    let win = rect_of(&s["window_rect"]);
    let margin = (16.0 * scale).round() as i32;
    assert_eq!((win.x, win.y), (work.x + margin, work.y + margin), "top-left corner: {win:?} in {work:?}");
    assert_eq!(s["popup"]["layout"], "right");
    assert_eq!(s["popup_corner"], "top-left");
    hide_and_wait(&app);
    drop(notepad);

    // Reset puts the popup page back to the defaults and keeps the comments.
    focus_settings(&app);
    page_to(&app, "popup");
    click_rect(sw(&settings_of(&app), "reset"));
    let text = wait_config(&app, "default opacity", "opacity = 0.68");
    assert!(text.contains("corner = \"bottom-right\"") && text.contains("max_width = 460") && text.contains("bars_always_visible = false"), "{text}");
    assert!(text.contains("layout = \"def\""), "{text}");
    assert!(text.starts_with("# my own note") && text.contains("future_key = 7  # keep me"), "{text}");
    let s = wait_settings(&app, "defaults shown", |s| s["values"]["opacity"] == 68.0 && s["corner"] == "bottom-right" && s["bars"] == false);
    assert_eq!(s["values"]["width"], 460.0);
    shot_settings(&app, "step16-settings-popup-reset");

    // Closing frees the window.
    assert_eq!(app.cli("settings close")["ok"], true);
    wait_settings(&app, "settings closed", |s| s["open"] == false);
    sleep(Duration::from_millis(800));
    let mb2 = app.state()["process"]["private_mb"].as_f64().unwrap();
    println!("[memory] private MB before open {mb0:.1}, open {mb1:.1}, after close {mb2:.1}");
    assert!(mb2 < mb1 + 1.0, "closing does not keep the window's memory: {mb1} -> {mb2}");
}

#[test]
#[ignore = "needs the real desktop"]
fn zb_settings_hotkeys_language_engine() {
    preflight();
    let app = App::start(None);
    open_settings(&app);

    // Capture a new translate combination by clicking the field and pressing it.
    let s = page_to(&app, "hotkeys");
    click_rect(sw(&s, "hotkeys.translate"));
    wait_settings(&app, "listening", |s| s["capturing"] == 0);
    shot_settings(&app, "step16-settings-capturing");
    input::chord(&[VK_CONTROL, VK_MENU, VK_SHIFT, KEY_6]);
    wait_config(&app, "the new combination", "translate = \"Ctrl+Alt+Shift+6\"");
    let s = app.wait_for("combination bound", 8, |s| s["hotkeys"]["active"]["translate"] == "Ctrl+Alt+Shift+6");
    assert_eq!(s["hotkeys"]["active"]["region"], "Ctrl+Alt+Shift+8", "the others stay bound after listening");
    let st = settings_of(&app);
    assert_eq!(st["capturing"], Value::Null);
    assert_eq!(st["hotkeys"][0], "Ctrl+Alt+Shift+6");

    // A combination another action uses is refused in plain words and nothing is written.
    click_rect(sw(&st, "hotkeys.translate"));
    wait_settings(&app, "listening", |s| s["capturing"] == 0);
    input::chord(&[VK_CONTROL, VK_MENU, VK_SHIFT, KEY_8]);
    let st = wait_settings(&app, "clash shown", |s| s["problems"][0].as_str().is_some_and(|p| !p.is_empty()));
    println!("[problem] {}", st["problems"][0]);
    assert!(st["problems"][0].as_str().unwrap().contains("Region"));
    shot_settings(&app, "step16-settings-hotkey-clash");
    sleep(Duration::from_millis(500));
    assert!(config_text(&app).contains("translate = \"Ctrl+Alt+Shift+6\""));
    // No modifier: refused too.
    click_rect(sw(&st, "hotkeys.proofread"));
    wait_settings(&app, "listening", |s| s["capturing"] == 2);
    key_tap(KEY_A);
    wait_settings(&app, "no-modifier problem", |s| s["problems"][2].as_str().is_some_and(|p| p.contains("Ctrl")));

    // Language and engine pages.
    let st = page_to(&app, "language");
    shot_settings(&app, "step16-settings-language");
    click_rect(sw(&st, "lang.pl"));
    wait_config(&app, "target pl", "target = \"pl\"");
    let s = app.wait_for("target applied", 8, |s| s["target_lang"] == "pl");
    assert_eq!(s["target_lang"], "pl");

    let st = page_to(&app, "engine");
    let chain0 = app.state()["engine"]["chain"].as_array().unwrap().clone();
    let n = chain0.len();
    click_rect(sw(&st, "models.input"));
    type_text("model-extra");
    key_tap(VK_RETURN);
    wait_config(&app, "the added model", "model-extra");
    let s = app.wait_for("chain rebuilt", 8, |s| s["engine"]["chain"].as_array().is_some_and(|c| c.len() == n + 1));
    assert_eq!(s["engine"]["chain"][n], "model-extra");
    let st = settings_of(&app);
    click_rect(sw(&st, &format!("model.{n}.up")));
    let s = app.wait_for("chain reordered", 8, |s| s["engine"]["chain"][n - 1] == "model-extra");
    assert_eq!(s["engine"]["chain"][n], chain0[n - 1]);
    click_rect(sw(&settings_of(&app), &format!("model.{}.remove", n - 1)));
    let s = app.wait_for("chain shortened", 8, |s| s["engine"]["chain"].as_array().is_some_and(|c| c.len() == n));
    assert_eq!(s["engine"]["chain"][n - 1], chain0[n - 1]);
    if e2e_provider() == "groq" {
        click_rect(sw(&settings_of(&app), "level.medium"));
        wait_config(&app, "reasoning medium", "reasoning_effort = \"medium\"");
    } else {
        click_rect(sw(&settings_of(&app), "level.low"));
        wait_config(&app, "thinking low", "thinking_level = \"low\"");
    }
    drag_slider(&app, "timeout", 100.0);
    wait_config(&app, "timeout", "timeout_s = 100");
    // The other provider: its own chain, the engine is rebuilt.
    let other = if e2e_provider() == "groq" { "gemini" } else { "groq" };
    click_rect(sw(&settings_of(&app), &format!("provider.{other}")));
    wait_config(&app, "provider switched", &format!("provider = \"{other}\""));
    let s = app.wait_for("engine switched", 8, |s| s["provider"] == other);
    assert_eq!(s["provider"], other);
    click_rect(sw(&settings_of(&app), &format!("provider.{}", e2e_provider())));
    app.wait_for("engine switched back", 8, |s| s["provider"] == e2e_provider());
    shot_settings(&app, "step16-settings-engine");

    // Closing and reopening shows the saved values.
    app.cli("settings close");
    wait_settings(&app, "closed", |s| s["open"] == false);
    open_settings(&app);
    let st = page_to(&app, "language");
    assert_eq!(st["target"], "pl");
    app.cli("settings close");
    wait_settings(&app, "closed", |s| s["open"] == false);
    // The new translate combination fires.
    let notepad = Notepad::open(app.dir.path(), &format!("nirukta_e2e_zb_{}.txt", nonce()), "Captured hotkey fires.");
    notepad.select_all();
    let s = trigger(&app, KEY_6);
    assert_eq!(s["phase"], "shown", "{s:#}\n{}", app.log_tail());
    hide_and_wait(&app);
}
