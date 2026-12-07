//! `cc-usage refresh` 와 `--full` 의 detached 갱신 — 가짜 usage API 서버로 끝까지 돌린다. 실제 keychain·API 에는
//! 닿지 않는다: keychain 항목은 없는 이름, API 주소는 이 테스트의 로컬 서버다.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const NOW: &str = "2026-09-16T07:40:00Z";
const EMAIL: &str = "a@example.com";

/// 요청마다 같은 응답을 돌려주는 로컬 HTTP 서버 — 받은 요청 머리는 `requests` 에 남는다.
struct FakeApi {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl FakeApi {
    fn start(status: &'static str, headers: &'static str, body: &'static str) -> FakeApi {
        FakeApi::start_with(status, headers, body, || {})
    }

    /// 요청을 받을 때마다 `on_request` 를 먼저 부른다 — 응답 사이에 일어나는 일(계정 전환 등)을 흉내 낸다.
    fn start_with(
        status: &'static str,
        headers: &'static str,
        body: &'static str,
        on_request: impl Fn() + Send + 'static,
    ) -> FakeApi {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/oauth/usage", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 8192];
                let mut head = Vec::new();
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&head).into_owned());
                on_request();
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        FakeApi { url, requests }
    }
}

const OK_BODY: &str = r#"{"five_hour":{"utilization":42,"resets_at":"2026-09-16T09:00:00Z"},"seven_day":{"utilization":10},"extra_usage":{"is_enabled":true,"used_credits":1160,"monthly_limit":5000}}"#;

/// 임시 HOME — 계정 파일(이메일)과 설정 파일을 둔다.
struct Home {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Home {
    fn new(email: Option<&str>, statusline: serde_json::Value) -> Home {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        if let Some(email) = email {
            std::fs::create_dir_all(path.join(".claude")).unwrap();
            std::fs::write(
                path.join(".claude/.claude.json"),
                format!(r#"{{"oauthAccount":{{"emailAddress":"{email}"}}}}"#),
            )
            .unwrap();
        }
        let mut statusline = statusline;
        statusline["keychainService"] = "cc-usage-test-absent".into();
        std::fs::write(path.join("config.json"), statusline.to_string()).unwrap();
        Home { _dir: dir, path }
    }

    fn account_file(&self) -> PathBuf {
        self.path.join(".claude/.claude.json")
    }

    fn bucket(&self, email: Option<&str>) -> PathBuf {
        cc_usage::claude_account::cache_bucket(
            &cc_usage::claude_account::cache_slot(
                &self.path.join(".cache"),
                &self.path.join(".claude"),
            ),
            email,
        )
    }

    fn command(&self, api: &str, env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cc-usage"));
        cmd.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.path)
            .env("CC_USAGE_CONFIG", self.path.join("config.json"))
            .env("CC_USAGE_API_URL", api)
            .env("CC_USAGE_NOW", NOW)
            .env("NO_COLOR", "1")
            .env("TZ", "UTC");
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd
    }

    fn refresh(&self, api: &str, env: &[(&str, &str)]) {
        let status = self
            .command(api, env)
            .args(["refresh"])
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn full(&self, api: &str, env: &[(&str, &str)], stdin: &str) -> String {
        let mut child = self
            .command(api, env)
            .args(["statusline"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    }
}

fn usage_json(bucket: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(bucket.join("usage.json")).unwrap()).unwrap()
}

const TOKEN_ENV: [(&str, &str); 1] = [("CC_USAGE_TEST_TOKEN", "tok-123")];
const MODEL_ONLY: &str = r#"{"model":{"display_name":"M"}}"#;

#[test]
fn refresh_fetches_into_the_logged_in_accounts_cache_and_full_draws_it() {
    let api = FakeApi::start("200 OK", "", OK_BODY);
    let home = Home::new(
        Some("a@example.com"),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    home.refresh(&api.url, &TOKEN_ENV);

    let req = api.requests.lock().unwrap().join("\n");
    assert!(
        req.contains("authorization: Bearer tok-123")
            || req.contains("Authorization: Bearer tok-123"),
        "{req}"
    );
    assert!(
        req.to_lowercase()
            .contains("anthropic-beta: oauth-2025-04-20"),
        "{req}"
    );
    // 토큰의 계정(이메일) 캐시에 쓴다.
    let usage = usage_json(&home.bucket(Some(EMAIL)));
    assert_eq!(usage["usage"]["five_hour"]["percent"], 42.0);
    assert_eq!(usage["usage"]["extra"]["used_credits"], 1160.0);
    // --full 은 갱신을 기다리지 않고 캐시를 그린다 — 크레딧은 남은 금액(5000-1160 cent).
    assert_eq!(
        home.full(&api.url, &TOKEN_ENV, MODEL_ONLY),
        "M · 5h 58% (↻09:00) · $38.40 ($50)\n"
    );
}

#[test]
fn refresh_records_rate_limits_with_retry_after_and_full_shows_the_reason() {
    let api = FakeApi::start("429 Too Many Requests", "Retry-After: 900\r\n", "{}");
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    home.refresh(&api.url, &TOKEN_ENV);
    let usage = usage_json(&home.bucket(Some(EMAIL)));
    assert_eq!(usage["last_error"], "rate limited (429)");
    assert_eq!(usage["failures"], 1);
    // backoff 는 1분이지만 서버가 15분을 말했다.
    assert_eq!(usage["backoff_until"], "2026-09-16T07:55:00Z");
    assert_eq!(
        home.full(&api.url, &TOKEN_ENV, MODEL_ONLY),
        "M · usage: rate limited (429)\n"
    );
    // backoff 중에는 다시 부르지 않는다.
    home.refresh(&api.url, &TOKEN_ENV);
    assert_eq!(api.requests.lock().unwrap().len(), 1);
}

#[test]
fn refresh_reports_auth_and_server_errors_without_calling_out_twice() {
    let api = FakeApi::start("401 Unauthorized", "", "{}");
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    home.refresh(&api.url, &TOKEN_ENV);
    assert_eq!(
        usage_json(&home.bucket(Some(EMAIL)))["last_error"],
        "unauthorized (401/403)"
    );

    let api = FakeApi::start("500 Internal Server Error", "", "upstream unavailable");
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    home.refresh(&api.url, &TOKEN_ENV);
    assert_eq!(
        usage_json(&home.bucket(Some(EMAIL)))["last_error"],
        "http 500: upstream unavailable"
    );
}

#[test]
fn refresh_without_a_token_records_why_and_never_calls_the_api() {
    let api = FakeApi::start("200 OK", "", OK_BODY);
    let home = Home::new(Some(EMAIL), serde_json::json!({"source": "api"}));
    home.refresh(&api.url, &[]);
    let error = usage_json(&home.bucket(Some(EMAIL)))["last_error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(error.starts_with("token not found ("), "{error}");
    assert!(api.requests.lock().unwrap().is_empty());
}

#[test]
fn refresh_reads_the_credentials_file_and_refuses_an_expired_token() {
    let api = FakeApi::start("200 OK", "", OK_BODY);
    let home = Home::new(Some(EMAIL), serde_json::json!({"source": "api"}));
    let creds = home.path.join(".claude/.credentials.json");
    std::fs::create_dir_all(creds.parent().unwrap()).unwrap();
    // 2026-09-16T07:40:00Z 보다 한 시간 전에 만료.
    std::fs::write(
        &creds,
        r#"{"claudeAiOauth":{"accessToken":"old","expiresAt":1757997600000}}"#,
    )
    .unwrap();
    home.refresh(&api.url, &[]);
    let error = usage_json(&home.bucket(Some(EMAIL)))["last_error"]
        .as_str()
        .unwrap()
        .to_string();
    // 원인이 앞, 어느 파일인지가 뒤.
    assert!(
        error.starts_with(cc_usage::claude_account::TOKEN_EXPIRED),
        "{error}"
    );
    assert!(
        error.ends_with(&format!("(file: {})", creds.display())),
        "{error}"
    );
    assert!(api.requests.lock().unwrap().is_empty());
}

#[test]
fn refresh_leaves_source_none_alone() {
    let api = FakeApi::start("200 OK", "", OK_BODY);
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "none", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    home.refresh(&api.url, &TOKEN_ENV);
    assert!(api.requests.lock().unwrap().is_empty());
    assert!(!home.bucket(Some(EMAIL)).join("usage.json").exists());
}

/// API key 로 도는 설정 폴더의 실측 꼴 — `oauthAccount` 없는 `.claude.json` 과 `env.ANTHROPIC_API_KEY` 가 있는 `settings.json`.
const NO_LOGIN_CLAUDE_JSON: &str =
    r#"{"customApiKeyResponses":{"approved":[],"rejected":[]},"mcpNeedsAuthNoticed":true}"#;
const KEY_SETTINGS: &str = r#"{"env":{"ANTHROPIC_API_KEY":"sk-ant-test-dummy"}}"#;

/// API key 세션에는 구독 한도가 없다 — 토큰이 있어도 부르지 않고 아무것도 쓰지 않는다. statusline 은 애초에 띄우지 않지만,
/// 계정 캐시가 뒤처진 사이에 띄운 갱신이나 손으로 부른 것도 여기서 멈춘다.
#[test]
fn refresh_leaves_an_api_key_session_alone() {
    let api = FakeApi::start("200 OK", "", OK_BODY);
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    std::fs::write(home.account_file(), NO_LOGIN_CLAUDE_JSON).unwrap();
    std::fs::write(home.path.join(".claude/settings.json"), KEY_SETTINGS).unwrap();
    home.refresh(&api.url, &TOKEN_ENV);
    assert!(api.requests.lock().unwrap().is_empty());
    assert!(!home.bucket(None).exists());
}

/// `--full` 은 응답이 필요하면 갱신을 detached 로 띄우고 바로 끝난다 — 다음 렌더가 그 결과를 그린다.
#[test]
fn full_spawns_a_detached_refresh_and_the_next_render_draws_it() {
    let api = FakeApi::start("200 OK", "", OK_BODY);
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    assert_eq!(home.full(&api.url, &TOKEN_ENV, MODEL_ONLY), "M · usage …\n");
    let usage = home.bucket(Some(EMAIL)).join("usage.json");
    for _ in 0..100 {
        if usage.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        usage.exists(),
        "detached 갱신이 5초 안에 캐시를 쓰지 않았다"
    );
    // 같은 시각이면 30초 안에 다시 띄우지 않는다(spawned_at).
    let state: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(home.bucket(Some(EMAIL)).join("state.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(state["spawned_at"], NOW);
    assert_eq!(
        home.full(&api.url, &TOKEN_ENV, MODEL_ONLY),
        "M · 5h 58% (↻09:00) · $38.40 ($50)\n"
    );
}

/// 계정 파일을 못 읽으면(원자적 재작성 중 등) 이 토큰이 누구 것인지 모른다 — 부르지도 쓰지도 않는다.
#[test]
fn refresh_without_a_readable_account_file_neither_calls_nor_writes() {
    let api = FakeApi::start("200 OK", "", OK_BODY);
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    std::fs::write(home.account_file(), "{ half written").unwrap();
    home.refresh(&api.url, &TOKEN_ENV);
    assert!(api.requests.lock().unwrap().is_empty());
    assert!(!home.bucket(None).join("usage.json").exists());
    assert!(!home.bucket(Some(EMAIL)).join("usage.json").exists());
}

/// 응답을 기다리는 사이 계정이 바뀌면(claude-swap 이 keychain 을 먼저 바꾸는 등) 그 응답은 버린다.
#[test]
fn refresh_drops_a_response_when_the_account_switched_mid_flight() {
    let target = Arc::new(Mutex::new(None::<PathBuf>));
    let swap = target.clone();
    let api = FakeApi::start_with("200 OK", "", OK_BODY, move || {
        if let Some(path) = swap.lock().unwrap().as_ref() {
            std::fs::write(path, r#"{"oauthAccount":{"emailAddress":"b@example.com"}}"#).unwrap();
        }
    });
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    *target.lock().unwrap() = Some(home.account_file());
    home.refresh(&api.url, &TOKEN_ENV);
    assert_eq!(api.requests.lock().unwrap().len(), 1);
    assert!(!home.bucket(Some(EMAIL)).join("usage.json").exists());
    assert!(!home
        .bucket(Some("b@example.com"))
        .join("usage.json")
        .exists());
}

#[test]
fn refresh_caps_an_absurd_retry_after_instead_of_crashing() {
    let api = FakeApi::start(
        "429 Too Many Requests",
        "Retry-After: 1000000000000000\r\n",
        "{}",
    );
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    home.refresh(&api.url, &TOKEN_ENV);
    let usage = usage_json(&home.bucket(Some(EMAIL)));
    assert_eq!(usage["last_error"], "rate limited (429)");
    assert_eq!(
        usage["backoff_until"], "2026-09-17T07:40:00Z",
        "하루로 자른다"
    );
}

/// `keychainService` 는 그것이 가리키는 폴더(configDir, 없으면 ~/.claude)의 세션에만 — 다른 계정 세션은 Claude Code 의 이름
/// 규칙(`Claude Code-credentials-<sha256(CLAUDE_CONFIG_DIR)[:8]>`)으로 간다. 안 그러면 그 토큰으로 남의 숫자를 그린다.
#[test]
fn keychain_setting_applies_only_to_its_own_config_dir() {
    let api = FakeApi::start("200 OK", "", OK_BODY);
    let home = Home::new(Some(EMAIL), serde_json::json!({"source": "api"}));
    let work = home.path.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join(".claude.json"),
        r#"{"oauthAccount":{"emailAddress":"w@example.com"}}"#,
    )
    .unwrap();
    home.refresh(&api.url, &[("CLAUDE_CONFIG_DIR", work.to_str().unwrap())]);
    let slot = cc_usage::claude_account::cache_slot(&home.path.join(".cache"), &work);
    let usage = usage_json(&cc_usage::claude_account::cache_bucket(
        &slot,
        Some("w@example.com"),
    ));
    let error = usage["last_error"].as_str().unwrap();
    // 설정의 keychain 항목(cc-usage-test-absent)은 기본 폴더 것이라 work 세션에서는 묻지도 않는다 — 그 폴더의 이름을 묻는다.
    let derived = cc_usage::claude_account::keychain_service(
        None,
        &home.path.join(".claude"),
        &work,
        work.to_str(),
        &home.path,
    );
    if cfg!(target_os = "macos") {
        assert!(
            error.contains(&format!("keychain: service {derived:?}")),
            "{error}"
        );
    }
    assert!(!error.contains("cc-usage-test-absent"), "{error}");
    assert!(api.requests.lock().unwrap().is_empty());
}

impl Home {
    fn run(&self, api: &str, env: &[(&str, &str)], args: &[&str]) -> (i32, String, String) {
        let out = self
            .command(api, env)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

/// `probe` — 원본 응답을 들여 써서 그대로 보인다(필드 확인용). 캐시는 쓰지 않는다.
#[test]
fn probe_prints_the_raw_usage_response() {
    let api = FakeApi::start(
        "200 OK",
        "",
        r#"{"seven_day":{"utilization":10},"new_field":[1,2]}"#,
    );
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "stdin", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    let (code, out, err) = home.run(&api.url, &TOKEN_ENV, &["probe"]);
    assert_eq!(code, 0, "{err}");
    let printed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(printed["new_field"], serde_json::json!([1, 2]));
    assert!(out.contains("\n  \""), "들여 쓰지 않았다: {out}");
    assert!(!home.bucket(Some(EMAIL)).join("usage.json").exists());
}

/// probe 의 실패는 이유와 함께 exit 1 — 토큰 없음·401·429.
#[test]
fn probe_fails_with_the_reason() {
    let no_token = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "credentialsFile": "/nonexistent/creds.json"}),
    );
    let (code, _, err) = no_token.run("http://127.0.0.1:1/usage", &[], &["probe"]);
    assert_eq!(code, 1);
    assert!(err.contains("token not found"), "{err}");

    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    for (status, want) in [
        ("401 Unauthorized", "cc-usage: unauthorized (401/403)"),
        ("429 Too Many Requests", "cc-usage: rate limited (429)"),
    ] {
        let api = FakeApi::start(status, "", "{}");
        let (code, _, err) = home.run(&api.url, &TOKEN_ENV, &["probe"]);
        assert_eq!((code, err.trim()), (1, want), "{status}");
    }
}

/// `doctor` — 설정·계정·토큰·크레딧·extra 를 줄마다. 크레딧 줄은 관측값이 계정 파일 힌트를 이긴다.
#[test]
fn doctor_reports_what_statusline_would_do() {
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({
            "source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN", "alertPercent": 80,
            // 마감에 걸리지 않아야 할 명령은 넉넉히 — 기본 300ms 는 CI 러너가 바쁘면 넘는다. 마감 동작은 `sleep 5` 가 본다.
            "extraCommands": [
                {"command": ["sh", "-c", "echo one; echo two"], "timeoutMs": 5000},
                {"command": ["tool", "{{session_id}}"]},
                {"command": ["rocky-test-no-such-tool"], "timeoutMs": 5000},
                {"command": ["sh", "-c", "echo boom >&2; exit 3"], "timeoutMs": 5000},
                {"command": ["sleep", "5"], "timeoutMs": 50},
                {"command": ["true"], "timeoutMs": 5000},
            ],
        }),
    );
    let (code, out, err) = home.run("http://127.0.0.1:1/usage", &TOKEN_ENV, &["doctor"]);
    assert_eq!(code, 0, "{err}");
    let home_dir = home.path.display().to_string();
    for want in [
        format!("config:        {home_dir}/config.json"),
        "source:        api".to_string(),
        format!("config_dir:    {home_dir}/.claude"),
        format!("계정:          {EMAIL}"),
        format!(
            "과금:          구독으로 본다 ({home_dir}/.claude/.claude.json 에 oauthAccount 있음)"
        ),
        "keychain:      cc-usage-test-absent".to_string(),
        format!("creds file:    {home_dir}/.claude/.credentials.json"),
        format!("cache dir:     {}", home.bucket(Some(EMAIL)).display()),
        "크레딧:        모름 (-)\n".to_string(),
        "alert:         임박 80% (0이면 소진만)".to_string(),
        "token:         ok (source=env:CC_USAGE_TEST_TOKEN, expires=unknown)".to_string(),
        "extraCommands: 6개".to_string(),
        "  [1] sh -c echo one; echo two".to_string(),
        "ms → one (외 1줄)".to_string(),
        "      건너뜀 — {{session_id}} 가 비어 있다".to_string(),
        "      미설치 — rocky-test-no-such-tool:".to_string(),
        "      비정상 종료 — exit status 3: boom".to_string(),
        "      타임아웃 — 50ms 를 넘겼다 (timeoutMs 로 늘릴 수 있다)".to_string(),
        "      출력 없음 — exit 0 이지만 stdout 이 비었다".to_string(),
        "\"state\": {}".to_string(),
    ] {
        assert!(out.contains(&want), "{want:?} 가 없다:\n{out}");
    }

    // --session 을 주면 치환한 argv 를 함께 보인다. 크레딧이 꺼진 관측값이면 꺼짐이라고 말한다.
    std::fs::create_dir_all(home.bucket(Some(EMAIL))).unwrap();
    std::fs::write(
        home.bucket(Some(EMAIL)).join("usage.json"),
        r#"{"usage":{"fetched_at":"2026-09-16T07:39:00Z","extra":{"enabled":false}}}"#,
    )
    .unwrap();
    let (_, out, _) = home.run(
        "http://127.0.0.1:1/usage",
        &TOKEN_ENV,
        &["doctor", "--session", "s-1"],
    );
    assert!(out.contains("session_id=있음"), "{out}");
    assert!(!out.contains("session_id=s-1"), "{out}");
    assert!(
        out.contains("  [2] tool {{session_id}}\n      = tool s-1\n"),
        "{out}"
    );
    assert!(out.contains("크레딧:        꺼짐 (usage.json)\n"), "{out}");
}

/// `doctor --report` — 화면에는 경로만, 파일(0600)에는 가린 doctor 출력과 실행 환경. token 값은 어디에도 없다.
#[test]
fn doctor_report_writes_a_masked_markdown_file() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new(
        Some(EMAIL),
        serde_json::json!({"source": "api", "tokenEnv": "CC_USAGE_TEST_TOKEN"}),
    );
    let (code, out, err) = home.run(
        "http://127.0.0.1:1/usage",
        &TOKEN_ENV,
        &["doctor", "--report", "--session", "s-secret-1"],
    );
    assert_eq!(code, 0, "{err}");
    let want = home.path.join(".cache/cc-usage/report-20260916-074000.md");
    assert_eq!(out, format!("{}\n", want.display()));
    let mode = std::fs::metadata(&want).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let report = std::fs::read_to_string(&want).unwrap();
    for wanted in [
        "# cc-usage 진단 보고서",
        "- USER: 없음",
        "```text\nkeychain",
        "계정:          a***@example.com",
        "config:        ~/config.json",
        "token:         ok (source=env:CC_USAGE_TEST_TOKEN",
    ] {
        assert!(report.contains(wanted), "{wanted:?} 가 없다:\n{report}");
    }
    let home_dir = home.path.display().to_string();
    for leaked in [EMAIL, home_dir.as_str(), "s-secret-1", "tok-123"] {
        assert!(!report.contains(leaked), "{leaked:?} 가 남았다:\n{report}");
    }
    assert!(report.ends_with("```\n"), "{report}");
}

/// 비기본 설정 폴더 세션은 그 폴더의 keychain 이름과 credentials 를 본다. 만료된 토큰은 이유와 출처를 함께.
#[test]
fn doctor_shows_the_session_dirs_keychain_and_expired_tokens() {
    let home = Home::new(Some(EMAIL), serde_json::json!({"source": "api"}));
    let work = home.path.join("work-claude");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"t","expiresAt":1000}}"#,
    )
    .unwrap();
    let env = [("CLAUDE_CONFIG_DIR", work.to_str().unwrap())];
    let (_, out, _) = home.run("http://127.0.0.1:1/usage", &env, &["doctor"]);
    // 그 폴더의 keychain 이름(Claude Code 규칙)을 보인다 — 기본 이름을 읽으면 기본 계정의 토큰을 집는다.
    let derived = cc_usage::claude_account::keychain_service(
        None,
        &home.path.join(".claude"),
        &work,
        work.to_str(),
        &home.path,
    );
    assert!(
        out.contains(&format!("keychain:      {derived} (acct=")),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "creds file:    {}/.credentials.json",
            work.display()
        )),
        "{out}"
    );
    assert!(out.contains("token:         oauth token expired (Claude Code를 한 번 사용하면 갱신됩니다) (source=file)"), "{out}");
    // 이 폴더에는 계정 파일이 없다 — 다른 계정의 파일로 넘어가지 않는다.
    assert!(
        out.contains("계정:          (계정 파일을 못 읽었다"),
        "{out}"
    );
}

/// 계정 파일을 못 읽으면(원자적 재작성 중 등) doctor 는 statusline 이 남긴 계정 캐시의 폴더를 보인다. 홈을 모르면 크레딧도
/// 모른다.
#[test]
fn doctor_falls_back_to_the_cached_account_bucket() {
    let home = Home::new(Some(EMAIL), serde_json::json!({"source": "api"}));
    let slot =
        cc_usage::claude_account::cache_slot(&home.path.join(".cache"), &home.path.join(".claude"));
    std::fs::create_dir_all(&slot).unwrap();
    std::fs::write(
        slot.join("account.json"),
        serde_json::json!({"source": home.account_file(), "email": EMAIL, "at": "-/-", "checked_at": NOW}).to_string(),
    )
    .unwrap();
    std::fs::write(home.account_file(), "{ half-written").unwrap();
    let (_, out, _) = home.run("http://127.0.0.1:1/usage", &[], &["doctor"]);
    assert!(
        out.contains(&format!(
            "cache dir:     {}",
            home.bucket(Some(EMAIL)).display()
        )),
        "{out}"
    );

    let (_, out, _) = home.run("http://127.0.0.1:1/usage", &[("HOME", "")], &["doctor"]);
    assert!(out.contains("크레딧:        모름 (-)\n"), "{out}");
}

/// API key 세션 — doctor 는 판정과 근거(로그인 기록이 없는 계정 파일, API key 가 있는 설정 파일)를 보이고, statusline 처럼
/// 토큰을 찾지 않는다. 계정 파일을 못 읽으면 statusline 이 남긴 계정 캐시를 근거로 보인다. 로그인 기록이 있거나 API key 가
/// 없으면 API 과금으로 보지 않는다.
#[test]
fn doctor_tells_an_api_billing_session_and_why() {
    let home = Home::new(Some(EMAIL), serde_json::json!({"source": "api"}));
    let logan = home.path.join(".claude-logan");
    std::fs::create_dir_all(&logan).unwrap();
    let claude_json = logan.join(".claude.json");
    let settings = logan.join("settings.json");
    std::fs::write(&claude_json, NO_LOGIN_CLAUDE_JSON).unwrap();
    std::fs::write(&settings, KEY_SETTINGS).unwrap();
    let env = [("CLAUDE_CONFIG_DIR", logan.to_str().unwrap())];
    let (code, out, err) = home.run("http://127.0.0.1:1/usage", &env, &["doctor"]);
    assert_eq!(code, 0, "{err}");
    for want in [
        format!(
            "과금:          API 과금 세션 — 한도 표시 없음 ({} 에 oauthAccount 없음 · {} 에 env.ANTHROPIC_API_KEY)\n",
            claude_json.display(),
            settings.display()
        ),
        "크레딧:        해당 없음 (API 과금 세션)\n".to_string(),
        "token:         (API 과금 세션 — 찾지 않았다)\n".to_string(),
    ] {
        assert!(out.contains(&want), "{want:?} 가 없다:\n{out}");
    }
    assert!(!out.contains("token not found"), "{out}");
    assert!(
        !out.contains("sk-ant-test-dummy"),
        "키 값이 새면 안 된다:\n{out}"
    );

    // 계정 파일이 깨져 있으면 statusline 이 남긴 계정 캐시를 근거로.
    let slot = cc_usage::claude_account::cache_slot(&home.path.join(".cache"), &logan);
    std::fs::create_dir_all(&slot).unwrap();
    std::fs::write(
        slot.join("account.json"),
        serde_json::json!({"source": claude_json, "email": "", "api_billing": true, "at": "-/-", "checked_at": NOW}).to_string(),
    )
    .unwrap();
    std::fs::write(&claude_json, "{ half-written").unwrap();
    let (_, out, _) = home.run("http://127.0.0.1:1/usage", &env, &["doctor"]);
    assert!(
        out.contains(&format!(
            "과금:          API 과금 세션 — 한도 표시 없음 (계정 캐시 {})\n",
            slot.join("account.json").display()
        )),
        "{out}"
    );

    // 로그인 기록이 있으면 API key 가 있어도 구독으로 보고 토큰을 찾는다(여기서는 없어서 이유가 나온다).
    std::fs::write(
        &claude_json,
        format!(
            r#"{{"oauthAccount":{{"emailAddress":"{EMAIL}","billingType":"stripe_subscription"}}}}"#
        ),
    )
    .unwrap();
    let (_, out, _) = home.run("http://127.0.0.1:1/usage", &env, &["doctor"]);
    assert!(
        out.contains(&format!(
            "과금:          구독으로 본다 ({} 에 oauthAccount 있음)\n",
            claude_json.display()
        )),
        "{out}"
    );
    assert!(out.contains("token:         token not found ("), "{out}");

    // 로그인 기록도 API key 도 없으면 API 과금으로 보지 않는다.
    std::fs::write(&claude_json, NO_LOGIN_CLAUDE_JSON).unwrap();
    std::fs::remove_file(&settings).unwrap();
    let (_, out, _) = home.run("http://127.0.0.1:1/usage", &env, &["doctor"]);
    assert!(
        out.contains(&format!(
            "과금:          API 과금으로 보지 않는다 ({} 에 oauthAccount 없음 · {} 에 API key 없음)\n",
            claude_json.display(),
            settings.display()
        )),
        "{out}"
    );
}
