//! 자동 업데이트 — 가짜 원격 · 체크아웃 · `cargo` 로 끝까지 돌린다. 실행 파일은 임시 폴더에 복사한 것이라 설치가 그 사본을
//! 덮고, 소스 자리는 `CC_USAGE_UPDATE_REPO` 로 돌려 이 레포를 건드리지 않는다.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const NOW: &str = "2026-09-16T07:40:00Z";
const INSTALLED: &str = "#!/bin/sh\necho new\n";

struct Sandbox {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Sandbox {
    /// 원격보다 한 커밋 뒤처진 `main` 체크아웃. `cargo_test` 는 가짜 `cargo test` 의 종료 코드다.
    fn new(auto_update: bool, cargo_test: i32) -> Sandbox {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let sb = Sandbox { _dir: dir, root };
        for d in ["home", "bin", "seed"] {
            std::fs::create_dir(sb.root.join(d)).unwrap();
        }
        std::fs::copy(env!("CARGO_BIN_EXE_cc-usage"), sb.exe()).unwrap();
        // build 는 지금 폴더(소스)에 산출물을 만든다. 부른 순서는 `cargo.log` 에 남는다.
        let cargo = format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\ncase $1 in\ntest) echo boom >&2; exit {cargo_test};;\n\
             build) mkdir -p target/release && printf '#!/bin/sh\\necho new\\n' > target/release/cc-usage;;\nesac\n",
            sb.root.join("cargo.log").display()
        );
        let path = sb.root.join("bin/cargo");
        std::fs::write(&path, cargo).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            sb.root.join("config.json"),
            format!(r#"{{"source":"none","autoUpdate":{auto_update}}}"#),
        )
        .unwrap();

        let seed = sb.root.join("seed");
        sb.git(&seed, &["init", "-q", "-b", "main"]);
        std::fs::write(seed.join(".gitignore"), "target\n").unwrap();
        sb.git(&seed, &["add", ".gitignore"]);
        sb.git(&seed, &["commit", "-q", "-m", "one"]);
        sb.git(&sb.root, &["clone", "-q", "seed", "src"]);
        sb.git(&seed, &["commit", "-q", "--allow-empty", "-m", "two"]);
        sb
    }

    fn exe(&self) -> PathBuf {
        self.root.join("cc-usage")
    }

    fn src(&self) -> PathBuf {
        self.root.join("src")
    }

    fn env(&self, cmd: &mut Command, now: &str) {
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env_clear()
            .env(
                "PATH",
                format!("{}:{path}", self.root.join("bin").display()),
            )
            .env("HOME", self.root.join("home"))
            .env("CC_USAGE_CONFIG", self.root.join("config.json"))
            .env("CC_USAGE_UPDATE_REPO", self.src())
            .env("CC_USAGE_NOW", now)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com");
    }

    fn git(&self, dir: &Path, args: &[&str]) {
        let mut cmd = Command::new("git");
        self.env(&mut cmd, NOW);
        let out = cmd.arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn run(&self, args: &[&str], now: &str) -> (bool, String) {
        let mut cmd = Command::new(self.exe());
        self.env(&mut cmd, now);
        let out = cmd.args(args).stdin(Stdio::null()).output().unwrap();
        let text = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    }

    fn cache(&self, file: &str) -> PathBuf {
        self.root.join("home/.cache/cc-usage").join(file)
    }

    /// 떼어 띄운 업데이트가 결과를 남길 때까지.
    fn wait_result(&self) -> serde_json::Value {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(raw) = std::fs::read(self.cache("update-result.json")) {
                return serde_json::from_slice(&raw).unwrap();
            }
            assert!(Instant::now() < until, "자동 업데이트가 끝나지 않았다");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn cargo_log(&self) -> String {
        std::fs::read_to_string(self.root.join("cargo.log")).unwrap_or_default()
    }

    fn replaced(&self) -> bool {
        std::fs::read(self.exe()).unwrap() == INSTALLED.as_bytes()
    }
}

#[test]
fn auto_update_is_due_once_a_day() {
    use cc_usage::update::auto_due;
    use chrono::{DateTime, TimeDelta, Utc};
    let now: DateTime<Utc> = NOW.parse().unwrap();
    assert!(auto_due(None, now));
    assert!(!auto_due(Some(now), now));
    assert!(!auto_due(Some(now - TimeDelta::hours(23)), now));
    assert!(auto_due(Some(now - TimeDelta::hours(24)), now));
    // 시계가 되돌아갔다 — 그 시각까지 멈춰 있지 않는다.
    assert!(auto_due(Some(now + TimeDelta::hours(1)), now));
}

#[test]
fn statusline_leaves_updates_alone_unless_enabled() {
    let sb = Sandbox::new(false, 0);
    assert!(sb.run(&["statusline"], NOW).0);
    assert!(!sb.cache("update-attempt.json").exists());
}

#[test]
fn statusline_installs_in_the_background_once_a_day() {
    let sb = Sandbox::new(true, 0);
    assert!(sb.run(&["statusline"], NOW).0);
    assert_eq!(sb.wait_result()["error"], "");
    assert_eq!(sb.cargo_log(), "test\nbuild\n");
    assert!(sb.replaced());
    // 임시 파일을 남기지 않는다.
    assert!(!std::fs::read_dir(&sb.root).unwrap().any(|e| e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains(".new-")));

    // 하루 안의 렌더는 다시 띄우지 않는다 — 띄웠다면 시도 시각이 바뀐다.
    std::fs::copy(env!("CARGO_BIN_EXE_cc-usage"), sb.exe()).unwrap();
    let attempt = std::fs::read(sb.cache("update-attempt.json")).unwrap();
    assert!(sb.run(&["statusline"], "2026-09-17T07:39:59Z").0);
    assert_eq!(
        std::fs::read(sb.cache("update-attempt.json")).unwrap(),
        attempt
    );
}

/// 시험에서 멈추면 쓰던 것을 그대로 두고 이유를 남긴다. 체크아웃은 이미 받았으므로, 다음 시도는 "받을 것 없음" 에서
/// 끝나지 않고 설치까지 가야 한다.
#[test]
fn a_failed_gate_keeps_the_binary_and_the_next_try_installs() {
    let sb = Sandbox::new(true, 1);
    let (ok, _) = sb.run(&["update", "--auto"], NOW);
    assert!(!ok);
    assert!(!sb.replaced());
    assert_eq!(sb.cargo_log(), "test\n");
    let (_, doctor) = sb.run(&["doctor"], NOW);
    assert!(
        doctor.contains("autoUpdate:    켜짐 (마지막 2026-09-16 07:40Z: 실패 — 테스트 실패"),
        "{doctor}"
    );

    let cargo = sb.root.join("bin/cargo");
    let fixed = std::fs::read_to_string(&cargo)
        .unwrap()
        .replace("exit 1", "exit 0");
    std::fs::write(&cargo, fixed).unwrap();
    let (ok, out) = sb.run(&["update", "--auto"], NOW);
    assert!(ok, "{out}");
    assert!(sb.replaced());
}

#[test]
fn auto_update_skips_other_branches_and_dirty_checkouts() {
    let sb = Sandbox::new(true, 0);
    std::fs::write(sb.src().join("wip"), "x").unwrap();
    let (ok, out) = sb.run(&["update", "--auto"], NOW);
    assert!(!ok && out.contains("커밋하지 않은 변경"), "{out}");
    std::fs::remove_file(sb.src().join("wip")).unwrap();
    sb.git(&sb.src(), &["checkout", "-q", "-b", "feat"]);
    let (ok, out) = sb.run(&["update", "--auto"], NOW);
    assert!(!ok && out.contains("main 이 아니라"), "{out}");
    assert!(!sb.replaced());
    assert_eq!(sb.cargo_log(), "");
}
