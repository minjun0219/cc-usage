//! `cc-usage probe` · `doctor` — 한도 줄이 왜 안 나오는지, extra 줄이 왜 안 붙는지를 사람이 보는 명령. cc-usage `probe` ·
//! `doctor` 의 이식. statusline 은 실패를 조용히 삼키므로 "왜" 는 여기서만 보인다.
//!
//! 진단은 실제 동작과 **같은 함수**로 계산한다 — 계정·토큰 자리(`Slot`·`find_token`), 과금 판정
//! (`claude_account::is_api_billing`), extra 실행(`bounded::run_extra`).
//! 따로 계산하면 둘이 어긋났을 때 화면이 실제 동작과 다른 말을 한다.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::claude_account;
use crate::config::StatuslineConfig;
use crate::limits::{account_cached, credits_enabled, AccountCache, StateFile, UsageCache};
use crate::statusline::extra::{describe, Vars};
use chrono::{DateTime, Local, SecondsFormat, Utc};

use crate::statusline_cache::{read, state_file, usage_file, Slot};
use crate::statusline_refresh::{fetch_raw, find_token};

/// doctor 의 한 줄 — 찍을 곳(`&mut dyn Write`)이 화면이면 닫힌 파이프, 버퍼면 실패할 일이 없어 쓰기 오류는 버린다.
macro_rules! say {
    ($out:expr) => {{
        let _ = writeln!($out);
    }};
    ($out:expr, $($arg:tt)*) => {{
        let _ = writeln!($out, $($arg)*);
    }};
}

/// `probe` — usage API 원본 응답(필드 확인용). JSON 이면 들여 써서, 아니면 그대로.
pub fn probe(cfg: &StatuslineConfig, now: DateTime<Utc>) -> Result<String, String> {
    let slot =
        Slot::from_env(cfg.config_dir.as_deref()).ok_or("HOME 을 몰라 계정을 정할 수 없다")?;
    let found = find_token(cfg, &slot, now)?;
    let token = claude_account::check_token(found.token, now)?;
    let body = fetch_raw(&token.access_token, now).map_err(|f| f.message)?;
    Ok(match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
        Err(_) => String::from_utf8_lossy(&body).into_owned(),
    })
}

/// `doctor [--session ID]` — 설정·계정·토큰·캐시·keychain 후보·extra 명령을 차례로 찍는다.
///
/// doctor 에는 Claude Code 세션이 없다 — `{{cwd}}` 는 지금 폴더로 채우고, `{{session_id}}` 는 `--session` 으로 받지 않으면 비워
/// 둔다(그 명령은 statusline 과 똑같이 건너뛴다고 나온다).
pub fn doctor(
    cfg: &StatuslineConfig,
    config_path: &Path,
    session: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(), String> {
    doctor_to(
        &mut std::io::stdout().lock(),
        cfg,
        config_path,
        session,
        now,
    )
}

/// `doctor` 의 몸통 — 찍을 곳을 받는다(화면, 또는 `report` 의 버퍼).
fn doctor_to(
    out: &mut dyn Write,
    cfg: &StatuslineConfig,
    config_path: &Path,
    session: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(), String> {
    if cfg!(target_os = "macos") {
        if let Some(items) = keychain_items() {
            say!(
                out,
                "keychain 후보:  {}개 (acct · 수정 시각 UTC)",
                items.len()
            );
            for item in &items {
                say!(out, "  {item}");
            }
        }
    }
    say!(out, "config:        {}", config_path.display());
    say!(out, "source:        {}", cfg.limits.source.as_str());
    #[cfg(feature = "cli")]
    say!(
        out,
        "autoUpdate:    {}",
        crate::update::auto_status(cfg.auto_update)
    );
    let slot = Slot::from_env(cfg.config_dir.as_deref());
    let home = std::env::var("HOME").unwrap_or_default();
    let home = Path::new(&home);
    let (state, usage, account, api_billing) = match &slot {
        Some(slot) => {
            say!(out, "config_dir:    {}", slot.config_dir.display());
            let (account, verdict, bucket) = account_bucket(slot);
            match (&account, slot.account_paths.first()) {
                (Some(a), _) if !a.email.is_empty() => say!(out, "계정:          {}", a.email),
                (Some(_), _) => say!(out, "계정:          (이메일 없음 — API 키 인증 등)"),
                (None, Some(path)) => {
                    say!(
                        out,
                        "계정:          (계정 파일을 못 읽었다 — {})",
                        path.display()
                    )
                }
                (None, None) => say!(out, "계정:          (계정 파일 후보 없음)"),
            }
            say!(out, "과금:          {}", verdict.describe());
            let settings_dir = claude_account::config_dir(None, cfg.config_dir.as_deref(), home);
            let env_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
            // account 도 함께 — 같은 이름에 account 만 다른 항목이 있으면 어느 쪽을 읽는지가 갈린다.
            say!(
                out,
                "keychain:      {} (acct={})",
                claude_account::keychain_service(
                    cfg.keychain_service.as_deref(),
                    &settings_dir,
                    &slot.config_dir,
                    env_dir.as_deref(),
                    home,
                ),
                crate::statusline_refresh::keychain_account(),
            );
            say!(
                out,
                "creds file:    {}",
                claude_account::credentials_file(
                    cfg.credentials_file.as_deref(),
                    &settings_dir,
                    &slot.config_dir,
                    home,
                )
                .display()
            );
            say!(out, "cache dir:     {}", bucket.display());
            let state: StateFile = read(&state_file(&bucket));
            let usage: UsageCache = read(&usage_file(&bucket));
            (state, usage, account, verdict.is_api())
        }
        None => {
            say!(
                out,
                "config_dir:    (HOME 을 몰라 계정·캐시를 정할 수 없다)"
            );
            (StateFile::default(), UsageCache::default(), None, false)
        }
    };

    // 크레딧이 켜져 있나 — usage 응답이 있으면 그것, 없으면 계정 파일의 힌트.
    let hint = account.as_ref().and_then(|a| a.extra_usage_enabled);
    let observed = usage.usage.as_ref().is_some_and(|u| u.extra.is_some());
    let from = if observed {
        "usage.json"
    } else {
        ".claude.json"
    };
    match credits_enabled(&usage, hint) {
        // API 과금 세션은 statusline 이 크레딧을 그리지 않는다 — 켜짐·꺼짐을 말하면 그리는 것처럼 읽힌다.
        _ if api_billing => say!(out, "크레딧:        해당 없음 (API 과금 세션)"),
        None => say!(out, "크레딧:        모름 (-)"), // 어느 쪽도 답을 내지 못했다
        Some(true) => say!(out, "크레딧:        켜짐 ({from})"),
        Some(false) => say!(out, "크레딧:        꺼짐 ({from})"),
    }
    say!(
        out,
        "alert:         임박 {:.0}% (0이면 소진만)",
        cfg.limits.alert()
    );

    match &slot {
        // statusline 과 refresh 가 찾지 않는 토큰을 doctor 도 찾지 않는다 — 없다는 오류가 고칠 문제처럼 보인다.
        Some(_) if api_billing => say!(out, "token:         (API 과금 세션 — 찾지 않았다)"),
        Some(slot) => match find_token(cfg, slot, now) {
            Ok(found) => {
                let expires = found.token.expires_at.map_or_else(
                    || "unknown".to_string(),
                    |at| {
                        at.with_timezone(&Local)
                            .to_rfc3339_opts(SecondsFormat::Secs, true)
                    },
                );
                match claude_account::check_token(found.token, now) {
                    Ok(_) => say!(
                        out,
                        "token:         ok (source={}, expires={expires})",
                        found.source
                    ),
                    Err(e) => say!(out, "token:         {e} (source={})", found.source),
                }
            }
            Err(e) => say!(out, "token:         {e}"),
        },
        None => say!(out, "token:         (HOME 을 몰라 찾지 않았다)"),
    }

    print_extras(out, cfg, session);

    let dump = serde_json::json!({ "state": state, "usage": usage });
    say!(
        out,
        "{}",
        serde_json::to_string_pretty(&dump).unwrap_or_default()
    );
    Ok(())
}

/// 계정·과금 방식과 그 캐시 폴더 — 계정 파일을 직접 읽고, 못 읽으면 statusline 이 남긴 계정 캐시로.
fn account_bucket(slot: &Slot) -> (Option<claude_account::AccountFile>, Verdict, PathBuf) {
    let (account, email, verdict) = match slot.read_account_at() {
        Some((path, a)) => {
            // statusline 과 같은 판정 — 설정 파일은 로그인 기록이 없을 때만 본다.
            let mut key_setting = None;
            claude_account::is_api_billing(&a, || {
                key_setting = slot.key_setting();
                key_setting.is_some()
            });
            let verdict = Verdict::File {
                path: path.display().to_string(),
                logged_in: a.logged_in,
                settings: claude_account::settings_file(&slot.config_dir)
                    .display()
                    .to_string(),
                key_setting,
            };
            let email = Some(a.email.clone());
            (Some(a), email, verdict)
        }
        None => {
            let cached: AccountCache = read(&slot.account_file());
            let source = slot.account_source();
            let email = account_cached(&source, &cached).map(str::to_owned);
            // 판정을 적기 전의 캐시(`None`)면 모른다.
            let verdict = match cached.api_billing.filter(|_| cached.source == source) {
                Some(api) => Verdict::Cached {
                    api,
                    from: slot.account_file().display().to_string(),
                },
                None => Verdict::Unknown,
            };
            (None, email, verdict)
        }
    };
    let bucket = slot.bucket(email.as_deref());
    (account, verdict, bucket)
}

/// doctor 가 보이는 과금 판정과 그 근거.
enum Verdict {
    /// 계정 파일(`path`)을 읽었다. `key_setting` 는 로그인 기록이 없을 때만 본 `settings` 의 API key 자리.
    File {
        path: String,
        logged_in: bool,
        settings: String,
        key_setting: Option<(PathBuf, &'static str)>,
    },
    /// 계정 파일을 못 읽어 statusline 이 남긴 계정 캐시(`from`)의 판정을 썼다.
    Cached { api: bool, from: String },
    /// 계정 파일도 계정 캐시도 답하지 못했다.
    Unknown,
}

impl Verdict {
    fn is_api(&self) -> bool {
        match self {
            Verdict::File {
                logged_in,
                key_setting,
                ..
            } => !logged_in && key_setting.is_some(),
            Verdict::Cached { api, .. } => *api,
            Verdict::Unknown => false,
        }
    }

    /// 판정과 근거 한 줄.
    fn describe(&self) -> String {
        match self {
            Verdict::File {
                path,
                key_setting: Some((settings, field)),
                ..
            } if self.is_api() => format!(
                "API 과금 세션 — 한도 표시 없음 ({path} 에 oauthAccount 없음 · {} 에 {field})",
                settings.display()
            ),
            Verdict::File {
                path,
                logged_in: true,
                ..
            } => format!("구독으로 본다 ({path} 에 oauthAccount 있음)"),
            Verdict::File { path, settings, .. } => format!(
                "API 과금으로 보지 않는다 ({path} 에 oauthAccount 없음 · {settings} 에 API key 없음)"
            ),
            Verdict::Cached { api: true, from } => {
                format!("API 과금 세션 — 한도 표시 없음 (계정 캐시 {from})")
            }
            Verdict::Cached { api: false, from } => format!("구독으로 본다 (계정 캐시 {from})"),
            Verdict::Unknown => {
                "모름 — 구독으로 본다 (계정 파일도 계정 캐시도 답하지 않았다)".into()
            }
        }
    }
}

/// extra 명령을 statusline 과 같은 경로로 돌려 무슨 일이 났는지 말한다.
fn print_extras(out: &mut dyn Write, cfg: &StatuslineConfig, session: Option<&str>) {
    if cfg.extra_commands.is_empty() {
        say!(
            out,
            "extraCommands: 없음 (다른 도구 줄을 붙이는 법: {})",
            crate::profile::get().extra_commands_hint
        );
        return;
    }
    let cwd = std::env::current_dir()
        .map(|d| d.display().to_string())
        .unwrap_or_default();
    let session_id = session.unwrap_or_default();
    // 값은 찍지 않는다 — 있는지만. 치환 결과는 placeholder 가 있는 항목의 `=` 줄이 보인다.
    let shown = if session_id.is_empty() {
        "(비어 있음 — --session 으로 채운다)"
    } else {
        "있음"
    };
    say!(
        out,
        "extraCommands: {}개  cwd={cwd}  session_id={shown}",
        cfg.extra_commands.len()
    );
    let vars = Vars {
        session_id,
        cwd: &cwd,
    };
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = cfg
            .extra_commands
            .iter()
            .map(|c| scope.spawn(move || crate::bounded::run_extra(c, vars)))
            .collect();
        handles.into_iter().map(|h| h.join().ok()).collect()
    });
    for (i, (command, result)) in cfg.extra_commands.iter().zip(results).enumerate() {
        say!(out, "  [{}] {}", i + 1, command.command.join(" "));
        let Some((argv, probe)) = result else {
            say!(out, "      (실행 스레드가 죽었다)");
            continue;
        };
        // 치환 결과가 원인일 때가 있다 — placeholder 가 있었으면 실제 argv 도 보인다.
        if let Some(argv) = argv.filter(|a| *a != command.command) {
            say!(out, "      = {}", argv.join(" "));
        }
        say!(out, "      {}", describe(&probe, command.timeout()));
    }
}

/// keychain 에서 Claude Code 토큰처럼 보이는 항목들 — `security dump-keychain` 을 `-d` 없이 돌려 비밀은 찍지 않는다.
fn keychain_items() -> Option<Vec<KeychainItem>> {
    let argv = ["/usr/bin/security", "dump-keychain"].map(String::from);
    let out = crate::bounded::run(&argv, std::time::Duration::from_secs(10))?;
    Some(keychain_items_from(&String::from_utf8_lossy(&out)))
}

/// keychain 항목 하나의 이름·account·수정 시각 — 같은 이름에 account 만 다른 항목이 있으면 이 둘로 가른다.
#[derive(Debug, Clone, PartialEq)]
pub struct KeychainItem {
    pub service: String,
    /// `acct` — 비어 있으면(`<NULL>`) `None`.
    pub account: Option<String>,
    /// `mdat` 을 `YYYY-MM-DD HH:MMZ`(UTC)로.
    pub modified: Option<String>,
}

impl std::fmt::Display for KeychainItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let account = self.account.as_deref().unwrap_or("(없음)");
        let modified = self.modified.as_deref().unwrap_or("?");
        write!(f, "{} (acct={account}, {modified})", self.service)
    }
}

/// `dump-keychain` 출력 → `Claude Code` 로 시작하는 항목들(처음 나온 순서, 같은 이름·account 는 한 번). 항목은 `keychain:`
/// 줄로 시작하고 속성은 그 아래 들여쓴 줄이다 — `"acct"<blob>="minjun"`, `"mdat"<timedate>=0x…  "20261207034908Z\000"`.
pub fn keychain_items_from(dump: &str) -> Vec<KeychainItem> {
    let mut out: Vec<KeychainItem> = Vec::new();
    let mut push = |service: Option<String>, account: Option<String>, modified: Option<String>| {
        let Some(service) = service.filter(|s| s.starts_with("Claude Code")) else {
            return;
        };
        if !out
            .iter()
            .any(|i| i.service == service && i.account == account)
        {
            out.push(KeychainItem {
                service,
                account,
                modified,
            });
        }
    };
    let (mut service, mut account, mut modified) = (None, None, None);
    for line in dump.lines() {
        if line.starts_with("keychain:") {
            push(service.take(), account.take(), modified.take());
            continue;
        }
        let line = line.trim();
        if let Some(v) = line.strip_prefix(r#""svce"<blob>="#) {
            service = attribute_text(v);
        } else if let Some(v) = line.strip_prefix(r#""acct"<blob>="#) {
            account = attribute_text(v);
        } else if let Some(v) = line.strip_prefix(r#""mdat"<timedate>="#) {
            modified = attribute_text(v).and_then(|t| timedate(&t));
        }
    }
    push(service, account, modified);
    out
}

/// 속성 값의 글자 — `"x"` 는 그대로, `0x…  "x"` 꼴(찍을 수 없는 바이트가 섞인 값)은 따옴표 안, `<NULL>` 은 `None`.
fn attribute_text(value: &str) -> Option<String> {
    let start = value.find('"')?;
    let quoted = &value[start + 1..];
    let text = quoted.strip_suffix('"').unwrap_or(quoted);
    (!text.is_empty()).then(|| text.to_string())
}

/// `20261207034908Z\000` → `2026-12-07 03:49Z`.
fn timedate(raw: &str) -> Option<String> {
    let d = raw
        .get(..12)
        .filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
    Some(format!(
        "{}-{}-{} {}:{}Z",
        &d[..4],
        &d[4..6],
        &d[6..8],
        &d[8..10],
        &d[10..12]
    ))
}

/// `doctor --report` — doctor 출력을 개인 정보를 가린 Markdown 으로 `<cache>/cc-usage/report-<시각>.md`(0600)에 남기고 그
/// 경로를 준다. 다른 세션·머신에 파일 하나만 넘기면 진단이 따라가게 하려는 것이다. 버전·macOS·세션 환경 변수를 머리에
/// 붙인다. token 값은 doctor 가 애초에 찍지 않는다.
pub fn report(
    cfg: &StatuslineConfig,
    config_path: &Path,
    session: Option<&str>,
    now: DateTime<Utc>,
    version: &str,
) -> Result<PathBuf, String> {
    let slot = Slot::from_env(cfg.config_dir.as_deref())
        .ok_or("HOME 을 몰라 보고서를 둘 곳을 정할 수 없다")?;
    let dir = slot
        .dir
        .parent()
        .ok_or("캐시 폴더를 정할 수 없다")?
        .to_path_buf();

    let mut buf = Vec::new();
    if let Err(e) = doctor_to(&mut buf, cfg, config_path, session, now) {
        say!(&mut buf, "오류: {e}");
    }
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let header = ReportHeader {
        created: now
            .with_timezone(&Local)
            .to_rfc3339_opts(SecondsFormat::Secs, true),
        version: version.to_string(),
        macos: std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist")
            .ok()
            .and_then(|p| macos_version_from(&p)),
        claude_config_dir: env("CLAUDE_CONFIG_DIR"),
        user_set: env("USER").is_some(),
    };
    let masks = Masks {
        emails: slot.read_email().into_iter().collect(),
        home: env("HOME"),
        users: [
            env("USER"),
            crate::statusline_refresh::login_name(),
            Some(crate::statusline_refresh::keychain_account()),
        ]
        .into_iter()
        .flatten()
        .collect(),
        session: session.map(str::to_string),
    };
    let text = mask(
        &report_markdown(&header, &String::from_utf8_lossy(&buf)),
        &masks,
    );

    let path = dir.join(format!(
        "report-{}.md",
        now.with_timezone(&Local).format("%Y%m%d-%H%M%S")
    ));
    write_private(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// 0600 으로 쓴다 — 가렸어도 설정·경로가 들어 있다.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)
}

/// 보고서 머리 — doctor 가 찍지 않는 실행 환경.
pub struct ReportHeader {
    pub created: String,
    pub version: String,
    pub macos: Option<String>,
    pub claude_config_dir: Option<String>,
    /// `USER` 가 있나 — 없으면 keychain account 를 로그인 이름으로 정한다(`claude_account::keychain_account`).
    pub user_set: bool,
}

/// 머리 + doctor 출력 → Markdown(가리기 전).
pub fn report_markdown(header: &ReportHeader, doctor: &str) -> String {
    format!(
        "# {name} 진단 보고서\n\n\
         - 만든 시각: {created}\n\
         - {name}: {version}\n\
         - macOS: {macos}\n\
         - CLAUDE_CONFIG_DIR: {claude_config_dir}\n\
         - USER: {user}\n\n\
         가린 것: 계정 이메일(`a***@도메인`), 홈 경로(`~`), 사용자명(`<사용자명>`), session id(`<session>`). \
         token 값은 doctor 가 찍지 않는다.\n\n\
         ## doctor\n\n```text\n{doctor}{newline}```\n",
        name = crate::profile::get().name,
        created = header.created,
        version = header.version,
        macos = header.macos.as_deref().unwrap_or("알 수 없음"),
        claude_config_dir = header.claude_config_dir.as_deref().unwrap_or("(없음)"),
        user = if header.user_set { "있음" } else { "없음" },
        newline = if doctor.ends_with('\n') { "" } else { "\n" },
    )
}

/// 가릴 값들 — 이메일, 홈 경로, 사용자 이름(`USER`·로그인 이름·keychain account), session id.
#[derive(Debug, Default)]
pub struct Masks {
    pub emails: Vec<String>,
    pub home: Option<String>,
    pub users: Vec<String>,
    pub session: Option<String>,
}

/// 알려진 값만 가린다(추측으로 고르지 않는다). 이메일 → `a***@도메인`, 홈 → `~`, session id → `<session>`, 사용자 이름 →
/// `<사용자명>`. 긴 값부터 바꾼다 — 이메일·홈 경로 안에 사용자 이름이 들어 있을 수 있다. 사용자 이름은 앞뒤가 영숫자·`_` 가
/// 아닐 때만 바꾼다(다른 낱말 속 글자를 지우지 않게). `claude-code-user` 는 Claude Code 의 대체값이라 가리지 않는다.
pub fn mask(text: &str, masks: &Masks) -> String {
    let mut out = text.to_string();
    for email in masks.emails.iter().filter(|e| !e.is_empty()) {
        out = out.replace(email.as_str(), &mask_email(email));
    }
    if let Some(home) = masks.home.as_deref().filter(|h| h.len() > 1) {
        out = out.replace(home.trim_end_matches('/'), "~");
    }
    if let Some(session) = masks.session.as_deref().filter(|s| !s.is_empty()) {
        out = out.replace(session, "<session>");
    }
    let mut users: Vec<&str> = masks
        .users
        .iter()
        .map(String::as_str)
        .filter(|u| !u.is_empty() && *u != claude_account::KEYCHAIN_FALLBACK_ACCOUNT)
        .collect();
    users.sort_by_key(|u| std::cmp::Reverse(u.len()));
    users.dedup();
    for user in users {
        out = replace_word(&out, user, "<사용자명>");
    }
    out
}

/// `alice@example.com` → `a***@example.com`. `@` 가 없으면 통째로 `***`.
pub fn mask_email(email: &str) -> String {
    match email.split_once('@') {
        Some((local, domain)) => {
            let first: String = local.chars().take(1).collect();
            format!("{first}***@{domain}")
        }
        None => "***".into(),
    }
}

/// `word` 를 앞뒤가 영숫자·`_` 가 아닌 자리에서만 `with` 로.
fn replace_word(text: &str, word: &str, with: &str) -> String {
    let is_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(word) {
        // 바로 앞 글자 — 이번 조각 안에 없으면 이미 내보낸 쪽의 끝.
        let before = rest[..at].chars().last().or_else(|| out.chars().last());
        let after = rest[at + word.len()..].chars().next();
        out.push_str(&rest[..at]);
        if is_word(before) || is_word(after) {
            out.push_str(word);
        } else {
            out.push_str(with);
        }
        rest = &rest[at + word.len()..];
    }
    out.push_str(rest);
    out
}

/// `SystemVersion.plist` → `ProductVersion` 값.
pub fn macos_version_from(plist: &str) -> Option<String> {
    let after = plist.split_once("<key>ProductVersion</key>")?.1;
    let value = after.split_once("<string>")?.1.split_once("</string>")?.0;
    Some(value.trim().to_string()).filter(|v| !v.is_empty())
}
