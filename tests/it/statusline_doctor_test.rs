//! doctor 가 쓰는 조각 — keychain 후보 고르기와 extra 명령 한 번의 결과(statusline 과 같은 경로).

use cc_usage::statusline::extra::{ExtraCommand, Probe, Vars};
use cc_usage::statusline_doctor::{macos_version_from, mask, mask_email, Masks};

#[test]
fn keychain_candidates_are_claude_code_items_with_account_and_mtime() {
    let dump = r#"keychain: "/Users/x/Library/Keychains/login.keychain-db"
class: "genp"
attributes:
    "acct"<blob>="x"
    "mdat"<timedate>=0x32303236313230373033343930385A00  "20261207034908Z\000"
    "svce"<blob>="Claude Code-credentials"
keychain: "/Users/x/Library/Keychains/login.keychain-db"
class: "genp"
attributes:
    "acct"<blob>="Claude Code-credentials-zzz"
    "svce"<blob>="Slack Safe Storage"
keychain: "/Users/x/Library/Keychains/login.keychain-db"
class: "genp"
attributes:
    "acct"<blob>="unknown"
    "mdat"<timedate>=0x32303236313230343031303230335A00  "20261204010203Z\000"
    "svce"<blob>="Claude Code-credentials"
keychain: "/Users/x/Library/Keychains/login.keychain-db"
class: "genp"
attributes:
    "acct"<blob>=<NULL>
    "svce"<blob>="Claude Code-credentials-abc"
keychain: "/Users/x/Library/Keychains/login.keychain-db"
class: "genp"
attributes:
    "acct"<blob>="x"
    "mdat"<timedate>=0x32303236313230373033343930385A00  "20261207034908Z\000"
    "svce"<blob>="Claude Code-credentials"
"#;
    let items: Vec<String> = cc_usage::statusline_doctor::keychain_items_from(dump)
        .iter()
        .map(ToString::to_string)
        .collect();
    // 같은 이름이라도 account 가 다르면 따로 — 낡은 항목이 어느 쪽인지 수정 시각으로 가른다. 이름·account 가 같으면 한 번.
    assert_eq!(
        items,
        [
            "Claude Code-credentials (acct=x, 2026-12-07 03:49Z)",
            "Claude Code-credentials (acct=unknown, 2026-12-04 01:02Z)",
            "Claude Code-credentials-abc (acct=(없음), ?)",
        ]
    );
}

fn run(command: &[&str], timeout_ms: Option<u64>, session: &str) -> (Option<Vec<String>>, Probe) {
    let command = ExtraCommand {
        command: command.iter().map(|s| s.to_string()).collect(),
        timeout_ms,
    };
    cc_usage::bounded::run_extra(
        &command,
        Vars {
            session_id: session,
            cwd: "/w",
        },
    )
}

#[test]
fn run_extra_tells_why_a_line_did_not_attach() {
    let (argv, probe) = run(&["sh", "-c", "printf 'a\\n\\nb\\n'"], None, "");
    assert_eq!(argv.unwrap()[0], "sh");
    assert!(
        matches!(&probe, Probe::Ok { lines, .. } if lines == &[b"a".to_vec(), b"b".to_vec()]),
        "{probe:?}"
    );

    assert_eq!(
        run(&["t", "{{session_id}}"], None, "").1,
        Probe::Skipped {
            missing: Some("{{session_id}}")
        }
    );
    assert_eq!(run(&[], None, "s").1, Probe::Skipped { missing: None });
    assert!(matches!(
        run(&["rocky-test-no-such-tool"], None, "").1,
        Probe::NotFound(_)
    ));
    assert_eq!(
        run(
            &["sh", "-c", "echo out; echo 'first err\nsecond' >&2; exit 4"],
            None,
            ""
        )
        .1,
        Probe::Failed {
            error: "exit status 4".into(),
            stderr: "first err".into()
        }
    );
    assert_eq!(run(&["sleep", "5"], Some(50), "").1, Probe::Timeout);
    assert!(matches!(run(&["true"], None, "").1, Probe::Empty { .. }));
    // 백그라운드 자식이 stdout 을 붙잡으면 그 출력은 버린다.
    let (_, held) = run(&["sh", "-c", "echo x; sleep 3 &"], Some(2000), "");
    assert!(
        matches!(&held, Probe::Failed { error, .. } if error.contains("붙잡고")),
        "{held:?}"
    );
}

#[test]
fn report_masks_only_known_values() {
    let masks = Masks {
        emails: vec!["alice@example.com".into()],
        home: Some("/Users/alice".into()),
        users: vec!["alice".into(), "alice".into(), "claude-code-user".into()],
        session: Some("s-123".into()),
    };
    let text = "계정: alice@example.com\n\
                config: /Users/alice/.config/cc-usage/config.json\n\
                keychain: Claude Code-credentials (acct=alice)\n\
                후보: (acct=unknown) (acct=claude-code-user)\n\
                session_id=s-123 malice alice_x alice-x\n";
    assert_eq!(
        mask(text, &masks),
        "계정: a***@example.com\n\
         config: ~/.config/cc-usage/config.json\n\
         keychain: Claude Code-credentials (acct=<사용자명>)\n\
         후보: (acct=unknown) (acct=claude-code-user)\n\
         session_id=<session> malice alice_x <사용자명>-x\n"
    );
    assert_eq!(mask_email("no-at-sign"), "***");
}

#[test]
fn report_reads_the_macos_version() {
    let plist = "<dict>\n\t<key>ProductName</key>\n\t<string>macOS</string>\n\t<key>ProductVersion</key>\n\t<string>27.2</string>\n</dict>";
    assert_eq!(macos_version_from(plist).as_deref(), Some("27.2"));
    assert_eq!(macos_version_from("<dict></dict>"), None);
}
