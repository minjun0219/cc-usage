//! `cc-usage update [--check]` — 빌드한 소스 체크아웃(`REPO_PATH`)에서 받아 다시 설치한다.
//!
//! 기본은 부를 때만 돈다. 세션 도중에 동작이 조용히 바뀌는 것을 피하려는 것이고, 그런 어긋남은 실제로 사고를 냈다(설정이
//! 옛 플래그를 들고 있는데 바이너리가 그것을 모르는 상태). 설정의 `autoUpdate` 를 켠 머신에서만 statusline 이 하루 한 번
//! `update --auto` 를 detached 로 띄운다 — 하는 일과 멈추는 조건은 손으로 부른 것과 같고, `main` 이 아니면 더 멈춘다.
//!
//! 파일은 writer 를 나눈다: `update-attempt.json` 은 띄우는 statusline, `update-result.json` 은 `update --auto`.

use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::statusline_cache::{read, write};
use crate::statusline_refresh::Lock;

/// 자동 업데이트 간격 — 실패해도 다음 시도는 하루 뒤다(시험과 release 빌드를 되풀이하지 않는다).
const AUTO_INTERVAL: TimeDelta = TimeDelta::hours(24);
/// 테스트 전용 — 소스 체크아웃 자리를 바꾼다. 테스트가 이 레포를 pull 하지 않게.
const REPO_ENV: &str = "CC_USAGE_UPDATE_REPO";

/// 마지막 자동 시도 — statusline 이 띄우기 **전에** 적는다.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Attempt {
    at: Option<DateTime<Utc>>,
}

/// 마지막 자동 업데이트의 결과 — `doctor` 가 보인다.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Outcome {
    at: Option<DateTime<Utc>>,
    /// 비었으면 성공(받을 것이 없던 것도).
    error: String,
}

fn state_dir() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty())?;
    // 홈이 없으면(지워진 임시 폴더 등) 아무것도 만들지 않는다.
    Path::new(&home).is_dir().then(|| {
        let xdg = std::env::var("XDG_CACHE_HOME").ok();
        let root = crate::claude_account::cache_root(xdg.as_deref(), Path::new(&home));
        crate::claude_account::app_cache(&root)
    })
}

/// 자동 업데이트를 할 때인가 — 한 적이 없거나 하루가 지났다. 시각이 미래면(시계가 되돌아갔다) 다시 한다.
pub fn auto_due(last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    last.is_none_or(|at| at > now || now - at >= AUTO_INTERVAL)
}

/// `autoUpdate` 를 켠 statusline 이 줄을 낸 뒤 부른다 — 때가 됐으면 `update --auto` 를 떼어 띄우고 바로 돌아온다.
/// 시도를 먼저 적고, 적지 못하면 띄우지 않는다. 그러지 않으면 렌더마다 띄우게 된다.
pub fn spawn_auto_if_due(now: DateTime<Utc>) {
    if std::env::var_os(crate::profile::get().nested_env).is_some() {
        return;
    }
    let Some(file) = state_dir().map(|d| d.join("update-attempt.json")) else {
        return;
    };
    if !auto_due(read::<Attempt>(&file).at, now)
        || write(&file, &Attempt { at: Some(now) }).is_err()
    {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.args(["update", "--auto"])
        // 물려받은 GIT_DIR 은 `git -C` 를 이긴다 — 세션의 다른 저장소를 pull 하지 않게 뗀다.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        // 물어볼 터미널이 없다.
        .env("GIT_TERMINAL_PROMPT", "0");
    let _ = crate::statusline_refresh::detach(cmd);
}

/// `update --auto` — 결과를 화면 대신 파일에 남긴다. 다른 업데이트가 도는 중이면 아무것도 하지 않는다.
pub fn run_auto(now: DateTime<Utc>) -> Result<(), String> {
    let dir = state_dir().ok_or("HOME 을 몰라 상태를 남길 수 없습니다")?;
    let Some(_lock) = Lock::try_acquire(&dir.join("update.lock")) else {
        return Ok(());
    };
    // SAFETY: 이 프로세스의 우선순위만 낮춘다 — 시험과 빌드가 세션을 느리게 하지 않게. 실패해도 그대로 돈다.
    unsafe {
        libc::nice(10);
    }
    let repo = repo_path();
    let result = on_main(&repo).and_then(|()| apply(&repo, false));
    let error = result.as_ref().err().map(|e| brief(e)).unwrap_or_default();
    let _ = write(
        &dir.join("update-result.json"),
        &Outcome {
            at: Some(now),
            error,
        },
    );
    result
}

/// 자동은 `main` 만 받는다 — 작업 중인 브랜치를 묻지 않고 설치하지 않는다.
fn on_main(repo: &Path) -> Result<(), String> {
    let branch = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    match branch.trim() {
        "main" => Ok(()),
        other => Err(format!("main 이 아니라 건너뜁니다: {other}")),
    }
}

/// 여러 줄 오류의 앞 두 줄 — `doctor` 한 줄에 싣는다.
fn brief(error: &str) -> String {
    let lines: Vec<&str> = error.lines().map(str::trim).take(2).collect();
    lines.join(" ").chars().take(200).collect()
}

/// `doctor` 의 `autoUpdate:` 줄.
pub fn auto_status(enabled: bool) -> String {
    if !enabled {
        return "꺼짐".into();
    }
    let result: Outcome = state_dir()
        .map(|d| read(&d.join("update-result.json")))
        .unwrap_or_default();
    match result.at {
        None => "켜짐 (아직 끝난 적 없음)".into(),
        Some(at) => {
            let at = at.format("%Y-%m-%d %H:%MZ");
            if result.error.is_empty() {
                format!("켜짐 (마지막 {at}: 성공)")
            } else {
                format!("켜짐 (마지막 {at}: 실패 — {})", result.error)
            }
        }
    }
}

fn repo_path() -> PathBuf {
    std::env::var_os(REPO_ENV)
        .filter(|p| !p.is_empty())
        .map_or_else(|| PathBuf::from(crate::REPO_PATH), PathBuf::from)
}

/// `update [--check]` — 손으로 부른 것. 자동 업데이트와 겹치면 같은 체크아웃을 둘이 만지므로 기다리지 않고 멈춘다.
pub fn run(check: bool) -> Result<(), String> {
    let _lock = match state_dir().filter(|_| !check) {
        Some(dir) => Some(
            Lock::try_acquire(&dir.join("update.lock"))
                .ok_or("다른 업데이트가 도는 중입니다 (또는 cache 폴더에 쓸 수 없습니다)")?,
        ),
        None => None,
    };
    apply(&repo_path(), check)
}

/// 받고 → 게이트(`cargo test`)를 통과하면 → release 빌드를 지금 돌고 있는 바로 그 파일 자리에 설치한다.
fn apply(repo: &Path, check: bool) -> Result<(), String> {
    // .git 이 디렉터리인지로 판단하면 linked worktree 와 submodule 이 걸린다 — git 에게 묻는다.
    git(repo, &["rev-parse", "--git-dir"]).map_err(|out| {
        format!(
            "git 저장소가 아닙니다: {} (옮겼거나 지웠습니까?){}",
            repo.display(),
            indent(&out)
        )
    })?;
    println!("소스: {}", repo.display());

    // remote 를 적지 않는다 — upstream 이 origin 이 아닌 저장소에서 "origin" 을 박으면 낡은 데이터 위에서 비교한다.
    git(repo, &["fetch", "--quiet"]).map_err(|out| format!("fetch 실패{}", indent(&out)))?;
    // upstream 이 없으면 비교할 대상이 없다. 모르는 것을 "최신" 이라고 말하지 않는다.
    let (behind, ahead) = counts(repo).ok_or(
        "upstream 이 없어 비교할 수 없습니다 (브랜치가 원격을 추적하고 있습니까?)".to_string(),
    )?;
    // 지난번에 받기까지 하고 시험·빌드에서 멈췄으면 체크아웃만 최신이다 — 커밋이 같은지까지 봐야 설치를 다시 한다.
    let source = git(repo, &["describe", "--tags", "--always"]).unwrap_or_default();
    let source = source.trim();
    let stale = (behind, ahead) == (0, 0) && !source.is_empty() && source != crate::VERSION;
    match (behind, ahead) {
        (0, 0) if stale => println!(
            "받을 것은 없지만 설치된 것({})이 소스({source})와 다릅니다.",
            crate::VERSION
        ),
        (0, 0) => println!("최신입니다."),
        (0, a) => println!("원격보다 {a}커밋 앞서 있습니다 (받을 것 없음)."),
        (b, _) => println!("{b}커밋 뒤처져 있습니다."),
    }
    if check || (behind == 0 && !stale) {
        return Ok(());
    }

    // 커밋하지 않은 변경이 있으면 멈춘다 — 돌고 있는 바이너리가 하는 일의 소스가 어디에도 없게 된다.
    // status 실패를 무시하면 빈 출력이 "깨끗함" 으로 읽혀 그대로 설치까지 간다.
    let status = git(repo, &["status", "--porcelain"])
        .map_err(|out| format!("작업 트리 상태를 확인할 수 없습니다{}", indent(&out)))?;
    if !status.trim().is_empty() {
        return Err(format!(
            "커밋하지 않은 변경이 있습니다 — 먼저 정리하세요:{}",
            indent(&status)
        ));
    }
    git(repo, &["pull", "--ff-only", "--quiet"])
        .map_err(|out| format!("pull 실패 (갈라졌을 수 있습니다){}", indent(&out)))?;

    // 게이트를 통과하지 못한 것을 설치하지 않는다.
    println!("cargo test …");
    run_in(repo, "cargo", &["test", "--quiet"])
        .map_err(|out| format!("테스트 실패 — 설치하지 않습니다{}", indent(&out)))?;
    println!("cargo build --release …");
    run_in(repo, "cargo", &["build", "--release", "--quiet"])
        .map_err(|out| format!("빌드 실패{}", indent(&out)))?;
    let exe = install_target()?;
    let built = repo.join("target").join("release").join("cc-usage");
    let (built_s, exe_s) = (built.to_string_lossy(), exe.to_string_lossy());
    // 옆에 쓰고 rename 한다 — 열려 있는 세션이 초당 두 번 이 파일을 실행하므로 비거나 반쯤 쓰인 순간이 있으면 안 된다.
    let staged = format!("{exe_s}.new-{}", std::process::id());
    run_in(repo, "install", &["-m", "0755", &built_s, &staged])
        .and_then(|_| std::fs::rename(&staged, &exe).map_err(|e| e.to_string()))
        .map_err(|out| {
            let _ = std::fs::remove_file(&staged);
            format!("설치 실패 ({exe_s}){}", indent(&out))
        })?;
    let now = git(repo, &["describe", "--tags", "--always", "--dirty"]).unwrap_or_default();
    println!("{} → {}  ({exe_s})", crate::VERSION, now.trim());
    Ok(())
}

/// 이 업데이트가 덮어쓸 파일 — 지금 돌고 있는 바로 그 파일이다. 기본 자리(`make install` 의 PREFIX)에 설치하면, 바이너리를
/// 옮겨 뒀을 때 엉뚱한 파일을 갱신하고 성공이라 보고한다. 심링크는 실체까지 따라간다 — 링크를 파일로 덮어쓰지 않게.
fn install_target() -> Result<PathBuf, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("실행 파일 경로를 알 수 없습니다: {e}"))?;
    Ok(std::fs::canonicalize(&exe).unwrap_or(exe))
}

/// HEAD 가 upstream 보다 몇 커밋 뒤/앞인가. 비교 자체가 안 되면 None — 0/0 으로 뭉개면 호출자가 "최신" 으로 읽는다.
fn counts(repo: &Path) -> Option<(u32, u32)> {
    let out = git(
        repo,
        &["rev-list", "--left-right", "--count", "HEAD...@{u}"],
    )
    .ok()?;
    parse_counts(&out)
}

/// `rev-list --left-right --count HEAD...@{u}` 의 출력(`<ahead>\t<behind>`) → (behind, ahead).
pub fn parse_counts(out: &str) -> Option<(u32, u32)> {
    let mut it = out.split_whitespace();
    let ahead = it.next()?.parse().ok()?;
    let behind = it.next()?.parse().ok()?;
    it.next().is_none().then_some((behind, ahead))
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let repo_s = repo.to_string_lossy();
    let mut full = vec!["-C", &repo_s];
    full.extend_from_slice(args);
    run_in(repo, "git", &full)
}

/// 성공이면 stdout, 실패면 stdout+stderr(사람에게 보일 것).
fn run_in(dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "{program} {}: {}\n{text}",
            args.join(" "),
            out.status
        ))
    }
}

/// 여러 줄 출력을 들여 쓴다 — 비었으면 빈 문자열.
pub fn indent(s: &str) -> String {
    let s = s.trim_end_matches('\n');
    if s.is_empty() {
        return String::new();
    }
    format!("\n  {}", s.replace('\n', "\n  "))
}
