# cc-usage: Claude Code 작업 가이드

> **다시 살림 (2026-11-10).** 2026-10-06에 기능을 rocky(`rocky statusline`)로 옮기고 아카이브했다가, rocky 없이 쓰려고
> rocky 의 Rust 구현(`crates/rocky-core` · `crates/rocky-cli` 의 statusline 부분)을 그대로 가져와 Go 를 Rust 로 바꿨다. 모듈 이름을
> rocky 와 같게 둬 두 레포를 견주기 쉽게 한다. 아래 실측 기록은 Go 판 시절의 것이고 판단 근거로 남긴다.

Claude Code statusline. Rust 단일 크레이트(lib `cc_usage` + bin `cc-usage`). 의존성은 `Cargo.toml` 에 적힌 것만 —
새 런타임 의존성은 따로 논의한다(AGENTS.md "의존성 최소화").

**새 머신에 설치·적용하는 작업이면 [SETUP.md](SETUP.md)를 본다.** 이 문서와 AGENTS.md는 repo를 고치는 작업용이다.

## 구조

```
src/main.rs               명령 입구 (statusline, refresh, probe, doctor, config, update, version, guard = no-op) · 플래그 파서
src/help.rs               도움말 · `cc-usage config` 의 필드 표
src/profile.rs            이름 묶음(환경 변수 · 캐시 폴더 · 메시지 머리 · 갱신 인자) — 기본 cc-usage, 라이브러리로 싣는 쪽이 `profile::set`
src/config.rs             설정 파일(`config.json`, camelCase — rocky `rocky.json` 의 `statusline` 블록과 같은 모양)
src/limits.rs             순수 판정: stdin 파싱, 모드 선택, refresh 필요 여부, 크레딧 baseline, 경보 (+ limits/agy.rs)
src/claude_account.rs     순수 판정: 세션이 어느 계정인가, cache 자리, keychain 이름, token 파싱
src/statusline/           순수 렌더: full(줄) · width(표시 폭) · git(porcelain 파싱) · extra(extraCommands 정의·치환)
src/commands.rs           `statusline` 을 그리는 배선
src/statusline_cache.rs   cache 파일 읽고 쓰기(account/state/usage.json, 0600, atomic)
src/statusline_refresh.rs usage API 1회 조회(detached, flock, backoff), token 찾기(read-only)
src/statusline_doctor.rs  probe · doctor(`--report` 는 가린 Markdown 파일로)
src/bounded.rs            마감 있는 하위 프로세스(그룹째 kill) — git 과 extraCommands
src/update.rs             `update` — 소스 체크아웃에서 pull → cargo test → release 빌드 → 설치 (`autoUpdate` 면 하루 한 번 `--auto`)
tests/it/                 통합 테스트(실행 파일 하나 — 새 파일은 tests/it/main.rs 에 mod 로 단다)
tests/fixtures/statusline-full/   골든 픽스처 — 출력을 ANSI 까지 고정한다
config.schema.json        설정 JSON Schema — src/config.rs 와 함께 움직인다
examples/                 config, settings.json 예시, preview.sh
```

## 라이브러리로 쓰기 (rocky)

rocky 가 이 크레이트를 Cargo git dependency 로 싣는다(`default-features = false` — `cli` feature 의 `help` · `update` ·
`VERSION` 은 빠진다). 그래서 **이름을 코드에 박지 않는다**: 환경 변수 · 캐시 폴더 · `[cc-usage]` 머리 · User-Agent ·
갱신 명령줄은 `profile::get()` 에서 읽는다. 설정은 부르는 쪽이 읽어 넘긴다(`cmd_statusline(source, cfg)`,
rocky 는 `rocky.json` 의 `statusline` 블록을 `config::from_block` 으로). 공개 함수의 시그니처를 바꾸면 rocky 를 깨므로
PR 본문에 적는다.

## 불변 조건 (반드시 지킬 것)

1. `statusline`은 **network를 기다리지 않는다.** cc-usage 자신은 이 경로에서 API를 호출하지 않고, 갱신이 필요하면 `refresh`를 detached로 실행한 뒤 즉시 끝낸다.
   로컬 subprocess(`git status`, `extraCommands`)는 **반드시 타임아웃을 걸고** 실행한다. 실패·타임아웃은 그 세그먼트만 생략하고 나머지 줄은 그대로 출력한다.
   `extraCommands`에는 사용자가 network를 쓰는 명령을 넣을 수 있다. 그래서 타임아웃은 반드시 지킬 이 조건의 일부다. 타임아웃은 프로세스 **그룹째** 끊어야 한다. 자식이 stdout을 물려받으면 직접 프로세스만 죽여서는 pipe가 닫히지 않아 그대로 지연이 된다.
   spawn 은 뮤텍스로 한 번에 하나씩 한다 — macOS 에는 `pipe2` 가 없어 동시 spawn 이 파이프 끝을 남의 자식에게 넘길 수 있다.
2. `usage.json`은 `refresh`만, `state.json`은 `statusline`만 쓴다. writer를 섞지 않는다. 자동 업데이트도 같다 — `update-attempt.json`은 `statusline`만, `update-result.json`은 `update --auto`만.
3. credential 파일과 keychain은 읽기만 한다. token refresh 구현 금지.
4. 비공식 API 응답의 모든 필드는 optional로 취급한다. 파싱 실패로 statusline이 비면 안 된다.
5. `guard` 명령은 **아무것도 하지 않고 exit 0** 으로 끝난다(stdout 도 비운다). guard 는 2026-11-16에 뺐지만 예전 설치의
   `UserPromptSubmit` 훅에 남아 있을 수 있다. 이 명령을 지워 모르는 명령(exit 2)으로 떨어지면 Claude Code 가 모든 prompt 를 막는다.
6. 판단 로직은 순수 모듈(`limits` · `claude_account` · `statusline`)에 두고 "지금"(`DateTime<Utc>`)을 인자로 받아 테스트 가능하게 유지한다.
7. 계정은 **세션 환경**으로 정한다: 설정 폴더 = `CLAUDE_CONFIG_DIR` > `configDir` > `~/.claude`. `CLAUDE_CONFIG_DIR` 이면 그 폴더의
   `.claude.json` 하나만 본다(못 읽어도 다른 후보로 넘어가지 않는다 — 다른 계정의 이메일을 집는다). 이 우선순위를 바꾸면 다른
   계정의 한도를 그리는 회귀가 난다. cache 는 `<cache>/cc-usage/<설정 폴더 해시>/<이메일 해시>/` 로 나눈다.
8. `none` 과 agy 는 Claude 쪽(token·API·cache·계정 파일)을 읽지도 쓰지도 않는다 — 같은 머신 Claude 세션의 숫자가 다른 호스트 줄에 그려진다.
9. 테스트는 실제 token·API 에 닿으면 안 된다. macOS keychain 은 HOME 과 무관하므로 statusline 을 그리는 테스트는 없는
   `keychainService` 와 테스트 전용 `CC_USAGE_API_URL`(죽은 주소)을 함께 건다.
10. API 과금 세션(`claude_account::is_api_billing` — `.claude.json` 에 `oauthAccount` 가 없고 **그리고** `settings.json` 에
    API key)은 `source` 와 무관하게 한도를 다루지 않는다. token·usage API·refresh·그 계정의 `state.json`/`usage.json` 을
    건드리지 않고, 계정 파일·`settings.json`·`account.json` 만 읽는다(쓰는 것은 `account.json`). stdin 이 `rate_limits` 를
    주면 구독이다. 판정 조건은 **실측한 신호만** 쓰고 하나만으로 판정하지 않는다 — 구독 세션을 API 과금으로 보면 한도가
    경고 없이 사라진다.

11. 자동 업데이트(`autoUpdate`)는 **기본 꺼짐**이고 cc-usage 실행 파일만 한다(rocky 처럼 라이브러리로 실으면 없다). statusline 은
    시도를 먼저 적고 떼어 띄울 뿐 기다리지 않는다 — 적지 못했는데 띄우면 렌더마다 시험과 빌드가 돈다. 테스트는
    `CC_USAGE_UPDATE_REPO`(테스트 전용)와 복사한 바이너리로 돌린다. 둘 중 하나라도 빠지면 이 레포를 pull 하거나 시험 바이너리를 덮는다.

## 개발

작업 방식(브랜치 정책 · 게이트 · preview · 설치 규칙)은 [AGENTS.md](AGENTS.md)에 있다.

## 실제 Team 계정으로 확인한 것 (2026-09-17)

`cc-usage probe` 1회 + 그 응답을 `CC_USAGE_API_URL`로 다시 넣어 end-to-end 확인.

- **`extra_usage`는 온다.** `is_enabled` · `used_credits` · `monthly_limit` · `utilization` 모두 채워져 온다.
- **`utilization`은 0-100이 맞다.** window(`five_hour`/`seven_day`)와 `extra_usage` 모두 같은 범위다.
- **`used_credits`는 cent가 맞다.** 응답이 `decimal_places: 2`를 같이 주고, `used_credits / monthly_limit`이 `extra_usage.utilization`과 정확히 맞아떨어진다. 즉 `credit_divisor: 100` 기본값이 옳다.
- window의 `limit_dollars` · `used_dollars` · `remaining_dollars`는 전부 `null`로 와서 금액 대신 `utilization`만 쓸 수 있다.
- `resets_at`은 epoch 대신 ISO8601 문자열로 온다 (`ParseInput`이 이미 양쪽을 받는다).

**`context_window`에는 `remaining_percentage`도 온다** (공식 문서 확인). 지금은 `used_percentage`만 쓰지만, ctx를 window처럼 "남은 비율"로 바꿔 표시하고 싶으면 `100 -` 계산 없이 그 필드를 쓰면 된다. `context_window_size`도 온다. 기본 200000이고 확장 모델은 1000000이다. **compaction 임계는 오지 않는다.** 그래서 ctx 색은 "위험"을 말하지 않고 차오르는 정도만 나타낸다.

**Team 계정과 개인 계정은 `organizationUuid`로 갈리지 않는다.** 개인 계정에도 이 필드가 있다(2026-09-18 양쪽 실측). `.claude.json`만으로 계정을 구분하려면 `oauthAccount.emailAddress`뿐이고, 두 계정 모두 채워져 온다. 확실히 구분하는 `organization_type`(`claude_team`)·`seat_tier`(`team_tier_1`)는 **`/api/oauth/profile`에** 있어서 API 호출이 필요하다. cc-usage는 아직 이 엔드포인트를 쓰지 않는다.

**`.claude.json`의 `oauthAccount.hasExtraUsageEnabled`로** 크레딧 활성 여부를 API 없이 알 수 있다. guard 가 쓰던 힌트이고, guard 를 뺀 뒤로는 `doctor` 의 `크레딧:` 줄만 쓴다(`limits::credits_enabled`). `usage.json`의 관측값이 있으면 그 값이 우선하고 없을 때만 이 힌트로 판단한다.

"필드 없음"과 `false`는 반드시 구분한다(그래서 `Option<bool>`이다). 같게 다루면 이 필드가 없는 설치에서 크레딧이 켜져 있어도 꺼진 것으로 단정한다.

**Team 계정은 `extra_usage.is_enabled: true`다** (2026-09-18 확인). 개인 계정의 `false`(`out_of_credits`)와 다르다.

**`COLUMNS`·`LINES`는 실제로 온다.** 이 맥의 Ghostty에서 `COLUMNS=127 LINES=72`로 확인했다(`extra_commands`로 환경을 출력해 봤다). statusline은 stdout이 pipe라 `tput`·ioctl로는 폭을 읽지 못한다. 대신 Claude Code가 렌더링 직전에 이 둘을 넣어 준다. 공식 문서에도 명시돼 있다. `LINES`는 아직 쓰지 않는다.

아직 쓰지 않는 필드: `decimal_places` · `currency`("USD") · `spend_limit_reached`. 앞 둘은 `credit_divisor`/`currency` 설정을 없앨 근거가 된다.

`disabled_reason` · `user_disabled`는 소진 뒤 크레딧 문구를 고르는 데 쓴다(`limits::CreditsDisabled`): `out of credits`(`out_of_credits`) ·
`credits off`(`*_level_disabled` 또는 `user_disabled: true`) · `no credits`(이유가 없거나 모르는 값, 이 필드를 담기 전의 캐시). 실측한 이유는
`out_of_credits`뿐이다. `*_level_disabled`는 Claude Code 2.1.358 바이너리의 문자열이고 usage API가 같은 값을 주는지는 확인하지 못했다.

## keychain service 이름 (2026-09-19 확인)

기본 `~/.claude`에서는 **접미사 없는 `Claude Code-credentials`다.** `doctor`로 token이 실제로
keychain에서 읽히는 것을 확인했다(`source=keychain`).

접미사가 붙은 항목(`Claude Code-credentials-28907b45` 등)이 이 맥에 **12개 실존한다.**
**다만 접미사가 무엇의 해시인지는 알아내지 못했다.** keychain 메타데이터에 경로 힌트가 없고(`acct`는 사용자명)
CLI가 Mach-O 바이너리라 문자열도 잡히지 않는다. 알아내려면 새 config dir로 한 번 로그인해야 하는데
token이 새로 발급되는 부작용이 있다.

> **이후 (2026-10-06, rocky 에서 실측).** 접미사는 `sha256(CLAUDE_CONFIG_DIR 값)` 앞 8자리다(Claude Code 2.1.289).
> 지금 코드는 이 규칙으로 찾는다(`claude_account::keychain_service`). 아래 "건너뛴다" 는 Go 판의 동작이다. keychain token 이
> 만료됐고 파일 token 이 유효하면 파일이 이긴다(낡은 keychain 항목이 실측으로 있었다).
>
> **이후 (2026-12-07, Claude Code 2.1.337).** 같은 service 에 account 만 다른 항목이 둘 있을 수 있다. Claude Code 는
> `acct=<사용자명>` 항목을 읽고 갱신하는데, `acct="unknown"` 항목이 12-04 뒤로 낡은 채 남아 `-a` 없는 조회가 그쪽을
> 돌려줬다(사흘 동안 `oauth token expired`). 그래서 Claude Code 와 같은 account 로 먼저 찾고, **그 항목이 없을 때만**(`security`
> 종료 코드 44) account 없이 찾는다 — 마감·잠긴 keychain 에서는 넘어가지 않는다(`claude_account::keychain_lookups`).
> account 규칙은 바이너리에서 읽었다: `USER`, 비었으면 로그인 이름, `[A-Za-z0-9._-]` 밖이거나 없으면 `claude-code-user`
> (`claude_account::keychain_account`). `USER` 가 없는 세션에서도 account 없이 찾지 않는 이유다. `doctor` 의 `keychain:` 줄에
> 찾는 account 가 나온다.

**규칙을 몰라도 막히지 않는다.** `cc-usage doctor`가 실제 keychain을 조회해 후보를 전부 나열하므로(항목마다 `acct`·수정 시각 —
같은 이름에 account 만 다른 낡은 항목도 여기서 가른다),
보고 `keychainService`에 적으면 된다. 규칙을 추론해 자동으로 고르려 들지 않는다.
틀린 추론으로 다른 계정의 token을 가져오는 것보다 사용자가 보고 고르는 편이 낫다.

### `CLAUDE_CONFIG_DIR`가 설정값보다 우선한다 (고침)

`claude auth status`를 다른 `CLAUDE_CONFIG_DIR`로 실행하면 **`loggedIn: false`가** 나온다. Claude Code는
config dir마다 credential을 따로 둔다. 그래서 cc-usage가 설정 파일의 `config_dir`를 우선하면,
환경변수를 바꾼 세션에서 **다른 계정의 token**으로 API를 호출한다. 숫자가 통째로 남의 것이 되는데
그럴듯해서 티도 안 난다. `ApplyDefaults`가 환경변수를 우선하게 고쳤다.

**그것만으로는 모자랐다.** `keychain_service` 기본값 `Claude Code-credentials`는 접미사가 없어
config dir와 무관하게 같은 값이다. `token.go`는 keychain을 먼저 본다. 그래서 `config_dir`를 옳게 맞춰도
keychain이 기본 계정 token을 먼저 가져와서 creds 파일 폴백까지 가지도 않았다. **비기본 config_dir이면
keychain 기본값을 주지 않는다**(건너뛰고 `<config_dir>/.credentials.json`만 본다). 못 찾으면 숫자가
나오지 않는다. 그래도 틀린 계정의 숫자보다 낫다. 그 dir의 keychain 이름을 아는 사용자가 설정에 적으면
그 이름을 그대로 쓴다.

## Antigravity(`agy`) statusLine 입력 (2026-10-01, agy 1.2.14 실측)

tmux로 agy를 실행해 statusLine에 stdin을 덤프하는 스크립트를 지정해 확인했다. 설정은
`~/.gemini/antigravity-cli/settings.json`의 `statusLine: {type: "command", command}`이다.

- **Claude Code와 같은 꼴이다.** `model.display_name` · `workspace.current_dir` · `cwd` ·
  `context_window.used_percentage`(+`remaining_percentage`·`context_window_size`=1048576) · `session_id` · `transcript_path`.
- **`rate_limits`는 없고 `quota`가 온다.** `gemini-5h` · `gemini-weekly` · `3p-5h` · `3p-weekly`, 각각
  `remaining_fraction`(0-1, **남은** 비율) · `reset_time`(ISO8601) · `reset_in_seconds`. 3p는 이름으로 보아
  Gemini가 아닌 모델(Claude·GPT-OSS) 몫이다. 대응표가 오지 않아 모델 이름으로 고른다.
- `product: "antigravity"`로 호스트를 구분한다. Claude Code payload에는 이 필드가 없다.
- `model.effort`는 **문자열**이다(Claude Code는 최상위 `effort.level` 객체). `display_name`에 이미
  "(High)"가 붙어 와서 쓰지 않는다.
- **`COLUMNS`·`LINES`를 넣어 주지 않는다.** 대신 stdin에 `terminal_width`가 온다. 지금 폭을 쓰는 곳은
  크레딧 줄 배치뿐이고 agy에는 크레딧이 없어 쓰지 않는다. `COLORTERM=truecolor`는 온다(Claude Code에는 오지 않음).
- `plan_tier`("Google AI Pro") · `email` · `agent_state` · `vcs` · `sandbox`도 온다. 쓰지 않는다.

## API 과금 세션 (2026-11-20)

구독 로그인 없이 API key 로 도는 세션에서 statusline 이 `usage: token not found (keychain: … not found; file: …)` 경고를 냈다.
이 세션에는 5h/7d 구독 한도가 없어 보여 줄 값이 없다. 경고가 아니라 "해당 없음" 이다.

**사용자 실측** (`CLAUDE_CONFIG_DIR=~/.claude-logan`, 전역 설정 `source: api`):

- `<configDir>/.claude.json` 에 **`oauthAccount` 가 없다.** 계정 관련 최상위 키는 `customApiKeyResponses` · `mcpNeedsAuthNoticed` 뿐이다.
- `<configDir>/settings.json` 의 `env` 에 **`ANTHROPIC_API_KEY` 가 있다.** `apiKeyHelper` 는 없다.
- keychain 에 `Claude Code-credentials-<sha256(dir)[:8]>` 항목이 없고 `.credentials.json` 도 없다.

> **정정.** 처음 보고는 "그 폴더 `.claude.json` 의 `oauthAccount.billingType` 이 `"prepaid"`" 였고 #25 가 그것으로 판정했다.
> 재현되지 않았다 — 그 폴더에서 `prepaid` 는 plugin 목록 캐시(`plugins/plugin-directory-cache-v2.json`)에만 있었다. 그래서
> `billingType` 판정을 걷어 내고 위 두 신호로 바꿨다. `billingType` 은 읽지도 보이지도 않는다(CodeQL 이 `billing` 이름을 개인
> 정보로 보고 doctor 출력에서 경고했고, 판정에 쓰지 않는 값이라 뺐다).

**Claude Code 2.1.329 바이너리** (npm `@anthropic-ai/claude-code-linux-x64`, 문자열 검색):

- OAuth 를 쓸지 정하는 함수가 API key 출처(`ANTHROPIC_API_KEY` · `apiKeyHelper`)가 잡히면 claude.ai OAuth 를 끈다. 대화형에서
  `ANTHROPIC_API_KEY` 는 `customApiKeyResponses` 에서 승인된 키일 때만 쓴다.
- "API Usage Billing" 표시는 OAuth 토큰(`claudeAiOauth`)에 inference scope 가 있느냐로 정한다(`billingType` 이 아니다).
- `oauthAccount` 는 OAuth 로그인·프로필 조회 때 쓰인다. `billingType` 은 프로필의 `organization.billing_type` 이고 null 이면 저장하지
  않는다. 크레딧 구매가 되는 구독 집합: `stripe_subscription` · `stripe_subscription_contracted` ·
  `stripe_subscription_enterprise_self_serve` · `aws_marketplace` · `c4e_consumption_trial` · `apple_subscription` ·
  `google_play_subscription`. `usage_based` 는 Enterprise 사용량 과금 좌석이다. `prepaid` 는 바이너리에 나오지 않는다.

**판정을 이렇게 정했다.** 로그인 기록(`oauthAccount`) 없음 **그리고** `settings.json` 에 API key(`env.ANTHROPIC_API_KEY` 또는
`apiKeyHelper`). stdin 이 `rate_limits` 를 주면 구독으로 본다. 하나만으로 판정하지 않는 이유: 로그인 기록만 없으면
`CLAUDE_CODE_OAUTH_TOKEN` 구독 세션일 수 있고(그 세션이 `oauthAccount` 를 쓰는지는 확인하지 못했다), API key 만 있으면 구독으로
로그인해 둔 세션일 수 있다(키를 승인하지 않았으면 구독으로 돈다). `claudeAiOauth` 부재는 쓰지 않는다 — 구독 세션에서 토큰을 못
읽는 경우와 구분되지 않고 statusline 경로에서 keychain 을 불러야 한다.

**알아보지 못하는 것:** 키를 셸 환경 변수·프로젝트 설정·관리 설정에 둔 세션, 로그인해 둔 채 키를 승인한 세션, Console 계정으로
OAuth 로그인한 세션(`oauthAccount` 가 생긴다 — 아직 실측하지 않았다). 그런 세션은 지금처럼 경고가 남는다(안전한 쪽).

## 미확인 사항 (실제 계정으로 검증 필요)

- 크레딧을 설정에서 껐을 때 `extra_usage.disabled_reason` · `user_disabled` 의 실제 값
- 크레딧으로 넘어간 뒤에도 stdin `rate_limits`가 100%로 유지되는지
- 구독 계정(Team · 개인)의 `oauthAccount.billingType` 실제 값
- `CLAUDE_CODE_OAUTH_TOKEN`(`claude setup-token`) 세션이 `oauthAccount` 를 쓰는지, Console OAuth 로그인 세션의 `.claude.json` 모양 (위 "API 과금 세션")
