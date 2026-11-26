//! Spawns the real binary and talks to it through the command pipe.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use std::{fs, thread};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_nirukta");

struct Instance {
    child: Child,
    config: PathBuf,
    logs: PathBuf,
}

impl Instance {
    fn start(dir: &Path, config_text: &str) -> Instance {
        let config = dir.join("config.toml");
        let logs = dir.join("logs");
        fs::write(&config, config_text).unwrap();
        let mut inst = Instance { child: spawn(&config, &logs, &[]), config, logs };
        let deadline = Instant::now() + Duration::from_secs(15);
        while inst.cli(&["state"]).status.code() != Some(0) {
            assert!(Instant::now() < deadline, "instance never answered");
            assert!(inst.child.try_wait().unwrap().is_none(), "instance exited early");
            thread::sleep(Duration::from_millis(100));
        }
        inst
    }

    fn cli(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .arg("--config")
            .arg(&self.config)
            .args(args)
            .env("NIRUKTA_LOG_DIR", &self.logs)
            .env("NIRUKTA_NO_DESKTOP", "1")
            .output()
            .unwrap()
    }

    fn state(&self) -> Value {
        let out = self.cli(&["state"]);
        serde_json::from_slice(&out.stdout).expect("state is one JSON line")
    }

    fn wait_exit(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if self.child.try_wait().unwrap().is_some() {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn spawn(config: &Path, logs: &Path, args: &[&str]) -> Child {
    Command::new(BIN)
        .arg("--config")
        .arg(config)
        .args(args)
        .env("NIRUKTA_LOG_DIR", logs)
        .env("NIRUKTA_NO_DESKTOP", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn command_reaches_running_instance_and_quit_exits() {
    let dir = tempfile::tempdir().unwrap();
    let mut inst = Instance::start(dir.path(), "[popup]\ncorner = \"top-left\"\n");

    let before = inst.state();
    assert_eq!(before["phase"], "idle");
    assert_eq!(before["last_command"], Value::Null);
    assert_eq!(before["popup_corner"], "top-left");

    assert_eq!(inst.cli(&["translate"]).status.code(), Some(0));
    let after = inst.state();
    assert_eq!(after["last_command"], "translate");
    assert_eq!(after["mode"], "translate");
    assert_eq!(after["phase"], "reading");

    assert_eq!(inst.cli(&["quit"]).status.code(), Some(0));
    assert!(inst.wait_exit(), "instance did not exit after quit");
    assert!(inst.child.try_wait().unwrap().unwrap().success());
}

#[test]
fn second_instance_exits_while_first_keeps_running() {
    let dir = tempfile::tempdir().unwrap();
    let mut inst = Instance::start(dir.path(), "");

    let mut second = spawn(&inst.config, &inst.logs, &[]);
    let started = Instant::now();
    let status = loop {
        if let Some(s) = second.try_wait().unwrap() {
            break s;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "second instance did not exit");
        thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success());
    assert!(inst.child.try_wait().unwrap().is_none(), "first instance died");
    assert_eq!(inst.state()["phase"], "idle");
}

#[test]
fn command_without_instance_fails() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(BIN)
        .arg("--config")
        .arg(dir.path().join("none.toml"))
        .arg("state")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not running"));
}

#[test]
fn config_hot_reload_is_visible_in_state() {
    let dir = tempfile::tempdir().unwrap();
    let inst = Instance::start(dir.path(), "[popup]\ncorner = \"top-left\"\n");
    assert_eq!(inst.state()["config_error"], Value::Null);

    let wait_for = |check: &dyn Fn(&Value) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let s = inst.state();
            if check(&s) {
                return;
            }
            assert!(Instant::now() < deadline, "state never changed: {s}");
            thread::sleep(Duration::from_millis(100));
        }
    };

    fs::write(&inst.config, "[popup]\ncorner = \"bottom-left\"\n").unwrap();
    wait_for(&|s| s["popup_corner"] == "bottom-left");

    fs::write(&inst.config, "[popup\n").unwrap();
    wait_for(&|s| s["config_error"].is_string());
    assert_eq!(inst.state()["popup_corner"], "bottom-left");
}
