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
use nirukta_platform_win::input::{self, VK_CONTROL, VK_ESCAPE, VK_F24, VK_MENU, VK_SHIFT};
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
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, IsIconic, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
    RegisterClassExW, SW_RESTORE, SW_SHOWNOACTIVATE, SendMessageW, SetForegroundWindow, ShowWindow, TranslateMessage,
    WM_CLOSE, WM_GETTEXT, WM_GETTEXTLENGTH, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, HSTRING, w};

const BIN: &str = env!("CARGO_BIN_EXE_nirukta");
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

struct App {
    _mock: MockServer,
    _rt: tokio::runtime::Runtime,
    dir: tempfile::TempDir,
    config: PathBuf,
    instance: String,
    child: std::sync::Mutex<Child>,
    clipboard: Clipboard,
}

impl App {
    fn start(proofread_answer: Option<&str>) -> App {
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
        std::fs::write(
            &config,
            format!(
                "[hotkeys]\ntranslate = \"Ctrl+Alt+Shift+7\"\nregion = \"Ctrl+Alt+Shift+8\"\nproofread = \"Ctrl+Alt+Shift+9\"\n\n\
                 [engine]\nendpoint = \"{}\"\nkeys_file = '{}'\ntimeout_s = 10\n\n[log]\nlevel = \"debug\"\n",
                mock.url(),
                keys.display()
            ),
        )
        .unwrap();
        let instance = format!("e2e{}", std::process::id());
        let child = Command::new(BIN)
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
        let out = Command::new(BIN)
            .arg("--config")
            .arg(&self.config)
            .arg(cmd)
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
