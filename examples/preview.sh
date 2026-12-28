#!/bin/sh
# make preview — 대표 상태들을 실제 바이너리로 렌더해 눈으로 확인한다.
#
# 표기·색·정렬 변경은 테스트로 잡히지 않는다. 손으로 JSON을 만들어야 하면
# 결국 안 보게 되므로 여기 고정해 둔다.
#
# 사용자의 실제 cache/token은 건드리지 않는다: 임시 XDG_CACHE_HOME을 쓰고,
# 조회가 불가능한 keychain/credentials를 가리켜 refresh가 network에 닿지
# 못하게 한다.
set -e
BIN=${1:-./target/release/cc-usage}
DIR=$(mktemp -d)
trap 'rm -rf "$DIR"' EXIT
export XDG_CACHE_HOME="$DIR/cache" CC_USAGE_CONFIG="$DIR/config.json"

# 배지는 로그인된 계정(.claude.json)으로 정해지므로 가짜 계정 파일을 심는다.
# HOME 을 임시 디렉터리로 돌려서 실제 계정을 건드리지 않는다.
mkdir -p "$DIR/home"
cat > "$DIR/home/.claude.json" <<'JSON'
{"oauthAccount":{"emailAddress":"preview@example.com"}}
JSON
export HOME="$DIR/home"

cat > "$DIR/config.json" <<JSON
{"source":"stdin", "alertPercent":90,
 "keychainService":"cc-usage-preview-absent",
 "credentialsFile":"$DIR/absent.json",
 "badges":{"preview@example.com":{"emoji":"🏢"}}}
JSON

# 배지 없는 설정 — 같은 상태를 배지 유무로 비교하려고 따로 둔다.
# 위 설정에서 badges 만 뺀 것을 그대로 적는다. 파생시키지 않는 이유는 의존성이다
# — cargo 와 make 만 있는 머신에서 make preview 가 돌아야 한다.
cat > "$DIR/config-nobadge.json" <<JSON
{"source":"stdin", "alertPercent":90,
 "keychainService":"cc-usage-preview-absent",
 "credentialsFile":"$DIR/absent.json"}
JSON

# 남은 양 기준(limitDisplay remaining) — 기본(쓴 양)과 같은 상태를 비교하려고 따로 둔다. 배지·캐시는 위 설정과 같다.
cat > "$DIR/config-remaining.json" <<JSON
{"source":"stdin", "alertPercent":90, "limitDisplay":"remaining",
 "keychainService":"cc-usage-preview-absent",
 "credentialsFile":"$DIR/absent.json",
 "badges":{"preview@example.com":{"emoji":"🏢"}}}
JSON

# 캐시는 설정 폴더·계정(이메일)마다 갈린다 — 자리는 doctor 가 실제 동작과 같은 함수로 알려 준다.
cache_dir() { "$BIN" doctor 2>/dev/null | sed -n 's/^cache dir: *//p'; }
NOW=$(date +%s)
CACHE=$(cache_dir)
mkdir -p "$CACHE"
cat > "$CACHE/usage.json" <<JSON
{"usage":{"fetched_at":"$(date -u -r "$NOW" +%Y-%m-%dT%H:%M:%SZ)",
  "extra":{"enabled":true,"used_credits":1160,"monthly_limit":5000}},
 "baseline":{"window_key":"5h","credits":1080,"at":"$(date -u -r "$NOW" +%Y-%m-%dT%H:%M:%SZ)"}}
JSON

# show 제목 payload [statusline 인자...]
show() {
	printf '\n\033[1m── %s\033[0m\n' "$1"
	payload=$2
	shift 2
	printf '%s' "$payload" | "$BIN" statusline "$@"
}

CWD=$(pwd)
R5=$((NOW + 4800))
R7=$((NOW + 187000))

show "평소" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"effort\":{\"level\":\"high\"},\"context_window\":{\"used_percentage\":41},\"workspace\":{\"current_dir\":\"$CWD\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":30,\"resets_at\":$R5},\"seven_day\":{\"used_percentage\":15,\"resets_at\":$R7}}}"

show "ctx·5h 높음 (경보 전)" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"context_window\":{\"used_percentage\":88},\"workspace\":{\"current_dir\":\"$CWD\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":72,\"resets_at\":$R5},\"seven_day\":{\"used_percentage\":55,\"resets_at\":$R7}}}"

show "임박 93% (경보 — 6초간 깜빡임)" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"workspace\":{\"current_dir\":\"$CWD\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":93,\"resets_at\":$R5}}}"

show "소진 100% + 크레딧 소진 중" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"workspace\":{\"current_dir\":\"$CWD\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":100,\"resets_at\":$R5},\"seven_day\":{\"used_percentage\":80,\"resets_at\":$R7}}}"

printf '\n\033[1m── 남은 양 기준 (limitDisplay remaining — 위와 같은 소진 상태)\033[0m\n'
CC_USAGE_CONFIG="$DIR/config-remaining.json" sh -c "printf '%s' '{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"workspace\":{\"current_dir\":\"$CWD\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":100,\"resets_at\":$R5},\"seven_day\":{\"used_percentage\":80,\"resets_at\":$R7}}}' | $BIN statusline"

show "git repo 밖" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"workspace\":{\"current_dir\":\"/tmp\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":30,\"resets_at\":$R5}}}"

# git 변경 표시 — 지금 checkout 에 기대면 깨끗한 트리에서는 볼 수가 없다. 임시 repo 에
# unstaged(*) · staged(+) · 충돌(!) · ahead/behind 를 한꺼번에 만든다. 사용자 git 설정은 읽지 않는다.
GIT_PREVIEW="$DIR/git"
(
	export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 \
		GIT_AUTHOR_NAME=preview GIT_AUTHOR_EMAIL=preview@example.com \
		GIT_COMMITTER_NAME=preview GIT_COMMITTER_EMAIL=preview@example.com
	mkdir -p "$GIT_PREVIEW" && cd "$GIT_PREVIEW"
	git init -q --bare -b main remote.git
	git init -q -b main work && cd work
	printf base > f && printf a > a && printf s > s && printf t > t
	git add f a s t && git commit -q -m base
	git remote add origin ../remote.git && git push -q -u origin main
	git clone -q ../remote.git ../other
	(cd ../other && printf theirs > f && printf s2 > s && printf t2 > t && git commit -q -am theirs && git push -q)
	printf ours > f && git commit -q -am ours
	git fetch -q
	git merge -q origin/main || true
	printf a2 > a
	# 원격 브랜치가 지워진 브랜치 — 머지 뒤 원격에서 지우면 이렇게 된다.
	cd "$GIT_PREVIEW" && git clone -q remote.git gone && cd gone
	git checkout -q -b feat && git push -q -u origin feat
	git push -q origin --delete feat && git fetch -q --prune
) >/dev/null 2>&1

show "git 변경 — unstaged * · staged + · 충돌 ! · ahead/behind" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"workspace\":{\"current_dir\":\"$GIT_PREVIEW/work\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":30,\"resets_at\":$R5}}}"

show "git 원격 브랜치 지워짐 — gone" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"workspace\":{\"current_dir\":\"$GIT_PREVIEW/gone\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":30,\"resets_at\":$R5}}}"

show "빈 payload — 직전 stdin 값을 cache에서 그대로 쓴다" ""

# ── 배지 ──────────────────────────────────────────────────────────
# 배지는 붙는 자리와 줄바꿈 판단을 바꾼다. 테스트로는 폭만 잡히고 색·간격은
# 눈으로 봐야 하므로, 경계 상태를 여기 고정해 둔다.
printf '\n\033[1m── 배지 없음 (같은 상태 비교용)\033[0m\n'
CC_USAGE_CONFIG="$DIR/config-nobadge.json" sh -c "printf '%s' '{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"effort\":{\"level\":\"high\"},\"context_window\":{\"used_percentage\":41},\"workspace\":{\"current_dir\":\"$CWD\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":30,\"resets_at\":$R5}}}' | $BIN statusline"

show "배지 + 평소" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"effort\":{\"level\":\"high\"},\"context_window\":{\"used_percentage\":41},\"workspace\":{\"current_dir\":\"$CWD\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":30,\"resets_at\":$R5}}}"

show "배지 + 경보 (배지와 빨간 배지가 한 줄에)" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"workspace\":{\"current_dir\":\"$CWD\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":93,\"resets_at\":$R5}}}"

# 직전 케이스가 남긴 한도 cache 를 지워야 진짜로 "아무것도 없는" 렌더가 된다.
# 소진 + 크레딧을 못 쓰는 까닭 셋 — 다 씀 / 꺼짐 / 이유 없음.
for extra in '"disabled_reason":"out_of_credits"' '"user_disabled":true' '"used_credits":0'; do
	cat > "$CACHE/usage.json" <<JSON
{"usage":{"fetched_at":"$(date -u -r "$NOW" +%Y-%m-%dT%H:%M:%SZ)","extra":{"enabled":false,$extra}}}
JSON
	show "소진 100% + 크레딧 못 씀 ($extra)" \
	 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"workspace\":{\"current_dir\":\"/tmp\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":100,\"resets_at\":$R5}}}"
done

rm -f "$CACHE/state.json" "$CACHE/usage.json"
show "배지만 (stdin 도 cache 도 빈 렌더)" \
 "{\"session_id\":\"s\"}"

# Team(api) 모드 — 한도 전에도 크레딧 줄이 뜬다. stdin 이 아니라 cache 의 usage 에서
# 한도가 오는 상황이라, rate_limits 없는 payload 와 창이 담긴 usage.json 으로 만든다.
API_DIR=$(mktemp -d)
export XDG_CACHE_HOME="$API_DIR/cache" CC_USAGE_CONFIG="$API_DIR/config.json"
cat > "$API_DIR/config.json" <<JSON
{"source":"api", "alertPercent":90,
 "keychainService":"cc-usage-preview-absent",
 "credentialsFile":"$API_DIR/absent.json"}
JSON
CACHE=$(cache_dir)
mkdir -p "$CACHE"
cat > "$CACHE/usage.json" <<JSON
{"usage":{"fetched_at":"$(date -u -r "$NOW" +%Y-%m-%dT%H:%M:%SZ)",
  "five_hour":{"percent":35,"resets_at":"$(date -u -r "$R5" +%Y-%m-%dT%H:%M:%SZ)"},
  "seven_day":{"percent":60,"resets_at":"$(date -u -r "$R7" +%Y-%m-%dT%H:%M:%SZ)"},
  "extra":{"enabled":true,"used_credits":1160,"monthly_limit":5000}}}
JSON

show "Team(api) — 한도 전에도 크레딧" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"effort\":{\"level\":\"high\"},\"context_window\":{\"used_percentage\":41},\"workspace\":{\"current_dir\":\"$CWD\"}}"
# source none — 다른 호스트(agy). 위와 같은 cache(한도·크레딧)가 있어도 한 글자도
# 새지 않아야 한다. payload 는 agy 꼴: rate_limits 없음, effort 없음.
show "source none (agy) — cache 가 있어도 한도·크레딧 없음" \
 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Gemini 2.5 Pro\"},\"context_window\":{\"used_percentage\":42.5},\"workspace\":{\"current_dir\":\"$CWD\"}}" \
 --source none
# API 과금 세션 — 구독 로그인 없이 API key 로 도는 설정 폴더(.claude.json 에 oauthAccount 없음, settings.json 의
# env 에 ANTHROPIC_API_KEY). source 가 api 여도 한도·상태 문구 없이 none 처럼 그린다. 고치기 전에 남은 실패 기록(token not
# found)이 있어도 새지 않아야 한다. 키는 가짜다.
API_BILLING="$API_DIR/claude-api"
mkdir -p "$API_BILLING"
cat > "$API_BILLING/.claude.json" <<'JSON'
{"customApiKeyResponses":{"approved":[],"rejected":[]}}
JSON
cat > "$API_BILLING/settings.json" <<'JSON'
{"env":{"ANTHROPIC_API_KEY":"sk-ant-preview-dummy"}}
JSON
(
	export CLAUDE_CONFIG_DIR="$API_BILLING"
	CACHE=$(cache_dir)
	mkdir -p "$CACHE"
	cat > "$CACHE/usage.json" <<'JSON'
{"last_error":"token not found (keychain: not found; file: No such file or directory)","failures":3}
JSON
	show "API 과금 세션 (oauthAccount 없음 + settings.json API key) — source api 여도 한도·경고 없음" \
	 "{\"session_id\":\"s\",\"model\":{\"display_name\":\"Opus 5\"},\"context_window\":{\"used_percentage\":41},\"workspace\":{\"current_dir\":\"$CWD\"}}"
)
# agy 호스트 — product: antigravity 면 source 와 무관하게 Claude 한도 경로를 타지 않고
# stdin 의 quota 를 그린다. 위 cache 가 그대로 있는 상태라 섞이지 않는지도 같이 본다.
# 버킷은 모델로 고른다(Gemini → gemini-*, 그 밖 → 3p-*).
R5ISO=$(date -u -r "$R5" +%Y-%m-%dT%H:%M:%SZ)
R7ISO=$(date -u -r "$R7" +%Y-%m-%dT%H:%M:%SZ)
agy_payload() { # 모델 gemini-5h남음 gemini-weekly남음 3p-5h남음 3p-weekly남음
	printf '{"product":"antigravity","model":{"display_name":"%s","effort":"high"},"context_window":{"used_percentage":12},"workspace":{"current_dir":"%s"},"quota":{"gemini-5h":{"remaining_fraction":%s,"reset_time":"%s"},"gemini-weekly":{"remaining_fraction":%s,"reset_time":"%s"},"3p-5h":{"remaining_fraction":%s,"reset_time":"%s"},"3p-weekly":{"remaining_fraction":%s,"reset_time":"%s"}}}' \
		"$1" "$CWD" "$2" "$R5ISO" "$3" "$R7ISO" "$4" "$R5ISO" "$5" "$R7ISO"
}
show "agy — Gemini 평소" "$(agy_payload 'Gemini 3.8 Flash (High)' 0.86 0.94 1 1)"
show "agy — Claude 모델은 3p 버킷 (주간 75% 사용)" "$(agy_payload 'Claude Opus 4.6 (Thinking)' 0.86 0.94 0.6 0.25)"
show "agy — 5h 소진 (깜빡이지 않고 배지로 고정)" "$(agy_payload 'Gemini 3.8 Flash (High)' 0 0.5 1 1)"
rm -rf "$API_DIR"
printf '\n'
