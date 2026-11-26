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
use nirukta_platform_win::input::{self, VK_CONTROL, VK_F24, VK_MENU, VK_SHIFT};
use serde_json::{Value, json};
use windows::ApplicationModel::DataTransfer::{Clipboard as WinClipboard, ClipboardHistoryItemsResultStatus};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject, GetDC, GetPixel,
    HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowExW, GetForegroundWindow,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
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
    let state = app.wait_for("region mode", 10, |s| s["mode"] == "region");
    assert_eq!(state["phase"], "reading");
    assert_eq!(state["foreground_at_hotkey"].as_i64(), Some(raw(notepad.hwnd)));
    assert_eq!(foreground_window() as i64, raw(notepad.hwnd));
    assert_eq!(notepad.text(), "region test");
}
