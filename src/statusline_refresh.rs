//! `cc-usage refresh` — usage API 를 한 번 불러 그 계정의 `usage.json` 을 고친다.
//!
//! statusline 은 네트워크를 기다리지 않는다. 갱신이 필요하면 이 명령을 **detached** 로 띄우고 바로 끝난다 — 자식이 세션
//! 환경(`CLAUDE_CONFIG_DIR` 등)을 그대로 물려받아 그 세션 계정의 토큰을 쓴다. 상주 프로세스로 두지 않는
//! 이유가 이것이다(상주 프로세스는 세션 환경을 볼 수 없다). 같은 계정의 갱신은 lock 으로 한 번에 하나만 돈다.
//!
//! 토큰은 읽기만 한다(갱신하지 않는다): `tokenEnv` → keychain(기본 설정 폴더만) → `.credentials.json`. 계정이 API 과금이면
//! (`claude_account::is_api_billing`) 토큰을 찾지도 않는다.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::time::Duration;

use crate::claude_account::{self, OauthToken};
use crate::config::StatuslineConfig;
use crate::limits::{
    apply_failure, apply_fetch, parse_usage_response, select, Input, Source, StateFile, UsageCache,
};
use chrono::{DateTime, TimeDelta, Utc};

use crate::statusline_cache::{read, state_file, usage_file, write, Slot};

/// usage API — 비공식이라 응답 구조가 바뀔 수 있고 rate limit 이 낮다.
const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const BETA_HEADER: &str = "oauth-2025-04-20";
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(3);

/// 갱신 한 번. 결과는 `usage.json` 에만 남는다 — 실패도 이유·backoff 로 기록해 statusline 이 그린다.
pub fn run(cfg: &StatuslineConfig, now: DateTime<Utc>) {
    if cfg.limits.source == Source::None {
        return;
    }
    let Some(slot) = Slot::from_env(cfg.config_dir.as_deref()) else {
        return;
    };
    // 홈이 없으면(지워진 임시 폴더 등) 아무것도 만들지 않는다.
    if !std::env::var("HOME").is_ok_and(|h| Path::new(&h).is_dir()) {
        return;
    }
    // 계정 파일을 직접 읽는다 — 토큰과 같은 계정의 캐시에 써야 한다. 못 읽으면(원자적 재작성 중 등) 이 계정이 누구인지
    // 모르는 것이라 쓰지 않는다 — `_` 에 쓰면 그 숫자가 나중에 다른 계정 줄에 나온다.
    let Some(account) = slot.read_account() else {
        return;
    };
    // API 과금 계정에는 구독 한도가 없다 — 토큰도 찾지 않고 아무것도 쓰지 않는다(statusline 은 애초에 띄우지 않는다. 계정
    // 캐시가 뒤처진 사이에 띄운 갱신이나 손으로 부른 것을 여기서 막는다).
    if claude_account::is_api_billing(&account, || slot.key_setting().is_some()) {
        return;
    }
    let email = account.email;
    let bucket = slot.bucket(Some(&email));
    let Some(_lock) = Lock::try_acquire(&bucket.join("refresh.lock")) else {
        return; // 다른 갱신이 도는 중
    };
    let mut usage: UsageCache = read(&usage_file(&bucket));
    let state: StateFile = read(&state_file(&bucket));
    if usage.backoff_until.is_some_and(|t| now < t) {
        return;
    }
    let result = load_token(cfg, &slot, now).and_then(|token| fetch(&token.access_token, now));
    // 그 사이 계정이 바뀌었으면(claude-swap 이 keychain 을 먼저 바꾸는 등) 이 응답이 누구 것인지 확신할 수 없다 — 버린다.
    if slot.read_email().as_deref() != Some(email.as_str()) {
        return;
    }
    match result {
        Ok(fetched) => {
            // 새 응답 기준으로 소진된 창 — 크레딧 기준선이 어느 창의 것인지 정한다.
            let mut next = usage.clone();
            next.usage = Some(fetched.clone());
            let hit_key = select(&cfg.limits, &Input::default(), &state, &next, now)
                .and_then(|lim| lim.exhausted_key());
            apply_fetch(&mut usage, fetched, hit_key, now);
        }
        Err(Failure {
            message,
            retry_after,
        }) => apply_failure(&mut usage, &message, retry_after, now),
    }
    let _ = write(&usage_file(&bucket), &usage);
}

/// statusline 이 갱신을 띄운다 — 새 세션(`setsid`)으로 떼어 내 statusline 이 끝나거나 끊겨도 살아남게 하고, 입출력은
/// 모두 버린다. 띄우지 못하면 `false`(다음 렌더가 다시 시도한다).
///
/// `source` 는 부모가 이번 실행에서 정한 값이다 — 환경 변수로 넘긴다. 넘기지 않으면 자식이 설정 파일이나 물려받은
/// 환경 변수로 다시 판단해 부모와 다른 모드로 돈다(물려받은 값이 `none` 이면 아무것도 안 한다).
pub fn spawn_detached(source: Source) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut cmd = std::process::Command::new(exe);
    let profile = crate::profile::get();
    cmd.args(profile.refresh_args)
        .env(profile.source_env, source.as_str());
    detach(cmd)
}

/// 새 세션(`setsid`)으로 떼어 띄우고 기다리지 않는다. 입출력은 모두 버린다. 띄우지 못하면 `false`.
pub(crate) fn detach(mut cmd: std::process::Command) -> bool {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: fork 와 exec 사이에서 setsid(2) 하나만 부른다 — async-signal-safe 하다.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    // git·extra 를 띄우는 스레드와 겹치면 그 파이프 끝을 이 자식이 물려받는다(`bounded` 의 주석) — 같은 잠금 아래서.
    let _guard = crate::bounded::spawn_lock();
    cmd.spawn().is_ok()
}

/// 실패 — 기록할 문구와, 서버가 말한 대기 시간(429 의 `Retry-After`).
#[derive(Debug)]
pub(crate) struct Failure {
    pub message: String,
    retry_after: TimeDelta,
}

impl From<String> for Failure {
    fn from(message: String) -> Failure {
        Failure {
            message,
            retry_after: TimeDelta::zero(),
        }
    }
}

fn load_token(
    cfg: &StatuslineConfig,
    slot: &Slot,
    now: DateTime<Utc>,
) -> Result<OauthToken, Failure> {
    let found = find_token(cfg, slot, now)?;
    claude_account::check_token(found.token, now).map_err(|e| match found.file {
        // 원인을 앞에, 어느 파일인지는 뒤에 — statusline 은 에러를 40바이트에서 자른다.
        Some(file) => Failure::from(format!("{e} (file: {})", file.display())),
        None => Failure::from(e),
    })
}

/// 찾은 토큰과 그 출처 — 만료는 아직 보지 않았다.
pub(crate) struct FoundToken {
    pub token: OauthToken,
    /// `env:<이름>` · `keychain` · `file`.
    pub source: String,
    /// 파일에서 읽었으면 그 경로.
    pub file: Option<std::path::PathBuf>,
}

/// 토큰을 찾는다(`tokenEnv` → keychain → `.credentials.json`). keychain 토큰이 만료됐으면 유효한 파일 토큰이 이긴다(cc-usage
/// 는 keychain 결과로 끝낸다 — 의도된 차이). 못 찾으면 후보마다의 이유를 모은 문구.
pub(crate) fn find_token(
    cfg: &StatuslineConfig,
    slot: &Slot,
    now: DateTime<Utc>,
) -> Result<FoundToken, String> {
    if let Some(var) = cfg.token_env.as_deref() {
        if let Some(v) = std::env::var(var)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            return Ok(FoundToken {
                token: OauthToken {
                    access_token: v,
                    expires_at: None,
                },
                source: format!("env:{var}"),
                file: None,
            });
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let home = Path::new(&home);
    // keychainService·credentialsFile 이 가리키는 폴더 — 설정의 configDir(세션 env 는 보지 않는다).
    let settings_dir = claude_account::config_dir(None, cfg.config_dir.as_deref(), home);
    let env_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
    let mut errors = Vec::new();
    // keychain 에서 찾았는데 만료됐으면 파일을 한 번 더 본다 — 세션을 다른 방식(launchd 아래 등)으로 띄우면 Claude Code 가
    // 파일에 쓰고 keychain 항목은 낡은 채 남는다(실측). 유효한 파일 토큰이 있으면 그쪽, 없으면 만료된 keychain 토큰을 돌려준다.
    let mut expired = None;
    if cfg!(target_os = "macos") {
        let service = claude_account::keychain_service(
            cfg.keychain_service.as_deref(),
            &settings_dir,
            &slot.config_dir,
            env_dir.as_deref(),
            home,
        );
        match from_keychain(&service) {
            Ok(token) if token.expires_at.is_some_and(|at| now > at) => {
                expired = Some(FoundToken {
                    token,
                    source: "keychain".into(),
                    file: None,
                })
            }
            Ok(token) => {
                return Ok(FoundToken {
                    token,
                    source: "keychain".into(),
                    file: None,
                })
            }
            Err(e) => errors.push(format!("keychain: service {service:?}: {e}")),
        }
    }
    let file = claude_account::credentials_file(
        cfg.credentials_file.as_deref(),
        &settings_dir,
        &slot.config_dir,
        home,
    );
    match std::fs::read_to_string(&file) {
        Ok(raw) => match claude_account::parse_token(&raw) {
            Ok(token)
                if expired.is_none()
                    || claude_account::file_beats_expired_keychain(&token, now) =>
            {
                return Ok(FoundToken {
                    token,
                    source: "file".into(),
                    file: Some(file),
                })
            }
            Ok(_) => {}
            Err(e) => errors.push(format!("file: {}: {e}", file.display())),
        },
        Err(e) => errors.push(format!("file: {}: {e}", file.display())),
    }
    if let Some(found) = expired {
        return Ok(found);
    }
    Err(format!("token not found ({})", errors.join("; ")))
}

/// account 항목을 먼저, 그 항목이 없을 때만 account 없이 — 순서와 이유는 `claude_account::keychain_lookups`.
fn from_keychain(service: &str) -> Result<OauthToken, String> {
    use crate::bounded::Outcome;
    let not_found = format!("exit status {}", claude_account::KEYCHAIN_NOT_FOUND_EXIT); // `bounded` 의 Failed.status 꼴
    for argv in claude_account::keychain_lookups(service, &keychain_account()) {
        match crate::bounded::run_detailed(&argv, KEYCHAIN_TIMEOUT).0 {
            Outcome::Ok(out) => return claude_account::parse_token(&String::from_utf8_lossy(&out)),
            Outcome::Failed { status, .. } if status == not_found => continue,
            Outcome::Failed { status, .. } => return Err(status),
            Outcome::Timeout => return Err("timed out".into()),
            Outcome::HeldPipes => return Err("held pipes".into()),
            Outcome::NotFound(e) | Outcome::SpawnError(e) => return Err(e),
        }
    }
    Err("not found".into())
}

/// 이 프로세스가 keychain 을 찾을 account — `USER` 와 로그인 이름으로 `claude_account::keychain_account`.
pub(crate) fn keychain_account() -> String {
    claude_account::keychain_account(
        std::env::var("USER").ok().as_deref(),
        login_name().as_deref(),
    )
}

/// 로그인 이름 — `getpwuid_r(geteuid())`, Node 의 `os.userInfo()` 가 읽는 자리. 못 얻으면 `None`.
pub(crate) fn login_name() -> Option<String> {
    let mut buf = vec![0 as libc::c_char; 4096];
    // SAFETY: passwd 는 C 구조체라 0 으로 채워도 유효하다. getpwuid_r 는 buf 안에만 문자열을 쓰고, 성공하면 result 가
    // &pwd 를 가리킨다 — pw_name 은 buf 를 가리키므로 buf 가 살아 있는 동안만 읽는다.
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = libc::getpwuid_r(
            libc::geteuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        );
        if rc != 0 || result.is_null() || pwd.pw_name.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr(pwd.pw_name)
            .to_str()
            .ok()
            .map(str::to_string)
    }
}

fn fetch(token: &str, now: DateTime<Utc>) -> Result<crate::limits::CachedUsage, Failure> {
    let body = fetch_raw(token, now)?;
    // 원인을 앞에, 요청 맥락은 뒤 괄호에 — statusline 은 에러를 40바이트에서 자르므로 앞이 원인이어야 읽힌다.
    parse_usage_response(&body, now)
        .map_err(|e| Failure::from(format!("{e} (GET {} → http 200)", usage_url())))
}

/// 테스트 전용 환경 변수(`profile::get().usage_url_env`, cc-usage 는 `CC_USAGE_API_URL`)가 가짜 서버 주소로 바꾼다 —
/// 사용자 표면이 아니다.
fn usage_url() -> String {
    std::env::var(crate::profile::get().usage_url_env).unwrap_or_else(|_| USAGE_URL.to_string())
}

/// usage API 를 한 번 부르고 200 이면 본문을 그대로 — `probe` 가 원본을 보이는 데도 쓴다.
pub(crate) fn fetch_raw(token: &str, now: DateTime<Utc>) -> Result<Vec<u8>, Failure> {
    let url = usage_url();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(FETCH_TIMEOUT))
        // 상태 코드는 직접 본다 — 에러로 바꾸면 429 의 Retry-After 와 본문을 잃는다.
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .get(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .header("anthropic-beta", BETA_HEADER)
        .header("Accept", "application/json")
        .header("User-Agent", crate::profile::get().name)
        .call()
        .map_err(|e| Failure::from(format!("Get {url:?}: {e}")))?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("Retry-After")
        .and_then(|v| v.to_str().ok())
        .map(|v| retry_after(v, now))
        .unwrap_or_default();
    let body = response
        .body_mut()
        .with_config()
        .limit(1 << 20)
        .read_to_vec()
        .map_err(|e| Failure::from(format!("read body: {e} (GET {url} → http {status})")))?;
    match status {
        429 => Err(Failure {
            message: "rate limited (429)".into(),
            retry_after,
        }),
        401 | 403 => Err("unauthorized (401/403)".to_string().into()),
        200 => Ok(body),
        _ => Err(format!(
            "http {status}: {}",
            truncate(&String::from_utf8_lossy(&body), 120)
        )
        .into()),
    }
}

/// `Retry-After` — 초, 또는 HTTP 날짜. 읽을 수 없으면 0.
fn retry_after(v: &str, now: DateTime<Utc>) -> TimeDelta {
    let v = v.trim();
    let wait = match v.parse::<i64>() {
        Ok(secs) => TimeDelta::try_seconds(secs).unwrap_or(MAX_RETRY_AFTER),
        Err(_) => DateTime::parse_from_rfc2822(v)
            .map(|t| t.with_timezone(&Utc) - now)
            .unwrap_or_default(),
    };
    // 터무니없는 값에 갇히지 않게 — 하루를 넘기면 하루로.
    wait.clamp(TimeDelta::zero(), MAX_RETRY_AFTER)
}

const MAX_RETRY_AFTER: TimeDelta = TimeDelta::hours(24);

/// 120바이트에서 자른다(글자 중간에서는 자르지 않는다).
fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    format!("{}…", &s[..s.floor_char_boundary(n)])
}

/// 파일(`refresh.lock` · `update.lock`)의 flock — 잡혀 있으면 기다리지 않고 포기한다. 놓는 것은 drop(파일을 닫으면 풀린다).
pub(crate) struct Lock {
    _file: std::fs::File,
}

impl Lock {
    pub(crate) fn try_acquire(path: &Path) -> Option<Lock> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path.parent()?)
            .ok()?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .ok()?;
        // SAFETY: 열어 둔 파일의 fd 에 flock(2) 만 건다.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        (rc == 0).then_some(Lock { _file: file })
    }
}
