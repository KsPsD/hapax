# hapax-cli

에이전트가 셸에서 부르는 검색 CLI `hapax` 다. MCP 도구로도 낸다([MCP 서버](#mcp-서버-hapax-mcp)). 데몬 없이 바이너리 하나와 말뭉치별 색인 파일로 돈다. 엔진은 [`hapax-core`](../hapax-core) 이고 tantivy 에 기대지 않는다.

첫 소비자(에이전트)의 요구에 맞췄다.

- 말뭉치가 그대로면 1초 안에 답한다. 조건은 새 프로세스 1회 왕복이고, 가장 큰 노트 말뭉치(A, 문서 8천여 개)에서 쟀다. 기본값 m-mixed 는 p95 0.79–0.82 s 다(두 회차, 리뷰 재측정 0.84–0.90 s, [results/w3-vault-lock.md](../../results/w3-vault-lock.md#cli-비용)). 1 s 까지 여유가 0.1–0.2 s 뿐이다. ws 는 0.12 s, M 은 0.62–0.63 s 다.
  - 파일이 바뀐 뒤 첫 `auto` 질의는 바뀐 파일만 분석해 이전 색인과 병합한다. 그다음 hit 파일의 줄을 다시 분석해 snippet 을 만든다.
  - ws·M 은 파일 100개까지 고쳐도 0.7 s 안이었다([results/w2-cli.md](../../results/w2-cli.md)). 다만 질의 하나(`hapax`, snippet 이 가벼운 질의)로 잰 값이다.
  - **m-mixed 는 파일을 고친 뒤 첫 질의가 질의에 따라 1 s 를 넘는다.** A 에서 파일 1개를 고친 뒤 노트 파일럿 질의 20개 × 3바퀴로 재면 p50 0.71 s, p95 1.11 s 이고 60회 가운데 7회가 1 s 를 넘었다(10개 수정은 p95 1.17 s, 7/60). 같은 측정에서 ws 는 p95 0.65 s 다. 질의 `hapax` 하나로는 p50 0.48 s, 최댓값 0.53 s 였다.
  - 예외: M·M-mixed 는 바이너리의 페이지 캐시가 비어 있으면(빌드·설치 직후, 재부팅 뒤, 메모리 압박) 사전 적재가 0.09 s 에서 0.7 s 남짓으로 늘어 왕복이 1초 근처이거나 넘는다(M-mixed 는 A 에서 1.05–1.08 s). 데워진 캐시의 자연 표본에서는 W3 cold 표본 480개 가운데 0번, W2 앞 두 회차에 한 번씩 나왔다. ws 는 그렇지 않다. 아래 "한계".
- **조용히 낡은 결과를 주지 않는다.** 질의마다 폴더를 stat 해 색인과 맞추고, hit 마다 원본 파일을 다시 확인한다.
- hit 에 절대 경로·줄 범위·헤딩 경로·짧은 snippet 이 있어 그 줄만 열어 보면 된다.
- 말뭉치를 이름으로 고른다.

## 쓰기

```sh
hapax search <질의> --corpus <이름> [--json] [-k 20] [--arm ws|m|m-mixed] [--k1 0.9 --b 0.4] [--refresh auto|never] [--explain]
hapax index  --corpus <이름> [--arm ws|m|m-mixed] [--threads N] [--full] [--json]   # 무조건 다시 색인: 모든 파일을 읽어 내용이 바뀐 문서만 분석(--full: 모두 분석)
hapax status --corpus <이름> [--json]                              # arm 마다 색인 유무·문서 수·낡은 정도·색인 시각·쓸 수 없는 까닭
hapax mcp    --corpus <이름> [--arm ws|m|m-mixed] [--k1 0.9 --b 0.4] [--refresh auto|never]   # stdio MCP 서버
```

| 인자 | 기본값 | 뜻 |
|---|---|---|
| `--arm` | `m-mixed` | 분석. `m-mixed` 는 형태소 + 복합어·활용형 원형(Nori `mixed`: 원형을 첫 조각과 같은 위치에 함께 남긴다), `m` 은 형태소(lindera ko-dic, Nori 기본값), `ws` 는 어절(tantivy `default` 와 같은 토큰 열). 셋 다 `hapax-core` 의 같은 분석기다 |
| `--k1`, `--b` | 0.9, 0.4 | BM25 매개변수 |
| `-k` | 20 | hit 수. 1–50 이고 넘으면 오류다 |
| `--refresh` | `auto` | 낡은 색인을 어떻게 다룰지(아래 "신선도") |
| `--explain` | 끔 | hit 마다 질의 단어별 `{term, count, df, idf, tf, contribution}`. 64 KiB 에 안 들어가면 버린다(`explain_dropped`) |
| `--threads` | 코어 수(8 까지) | 재색인 분석 스레드 수(`search`·`index`). 누적은 한 스레드다 |

기본값을 고른 근거:

- **m-mixed**: 노트 잠금셋(질의 80개, 판정 전에 정한 규칙)에서 ws 대비 승격한 셋(M-mixed·RRF(G, M)·RRF(ws, G, M)) 가운데 nDCG@10 Δ 가 가장 크고(+0.063, 95% CI [+0.017, +0.111], Holm p 0.034) 팔 하나뿐이다. 두 RRF 와는 갈리지 않는다. 남은 조건(가장 큰 말뭉치 A 의 cold 1회 왕복 p95 < 1 s)도 0.79–0.82 s(리뷰 재측정 0.84–0.90 s)로 넘었다([results/w3-vault-lock.md](../../results/w3-vault-lock.md)).
  - 그 전 기본값은 ws 였다. 노트 파일럿(질의 20개)에서 ws 가 M 보다 높았기 때문이다(nDCG@10 0.721 대 0.612, p 0.056, [results/w1-vault-pilot.md](../../results/w1-vault-pilot.md)). 잠금셋에서는 이 방향이 재현되지 않았다.
  - **ws 색인만 있던 사용자**: 업그레이드 뒤 `--arm` 없는 첫 `auto` 질의는 m-mixed 색인이 없어 전체 색인을 만든 뒤 답한다(A, 문서 8천여 개에서 8.7–9.6 s, 최대 RSS 약 0.6 GB. B 1.7 s, C 0.2 s). ws 색인은 지우지 않으므로 `--arm ws` 로 계속 쓸 수 있다. `--refresh never` 만 쓰면 m-mixed 색인이 없다는 오류로 끝나니 `hapax index` 를 한 번 돌린다. 그 오류 글은 남아 있고 그대로 쓸 수 있는 다른 arm 의 색인을 알려 준다("기본값이 m-mixed 로 바뀌었다. 있는 색인은 `--arm ws` 로 쓸 수 있다"). 설정이 바뀌어 쓸 수 없게 된 색인은 적지 않는다. `--arm` 을 직접 줬으면 "기본값이 바뀌었다"를 빼고, MCP 서버에서는 "서버를 `--arm ws` 로 띄우면 쓸 수 있다"로 쓴다.
- **(0.9, 0.4)**: MIRACL-ko 에서 두 arm 모두 (1.2, 0.75)보다 유의하게 나았다([results/w2-engine-core.md](../../results/w2-engine-core.md)).

종료 코드: 성공 0, 오류 1(메시지는 stderr), 인자 오류 2. 오류일 때 stdout 은 비어 있다(`--json` 이어도 JSON 을 내지 않는다).

## MCP 서버 (`hapax mcp`)

검색을 MCP 도구 하나(`search`)로 낸다. 셸을 열지 않고 검색만 에이전트에게 줄 때 쓴다. 본실험 B 조건의 도구가 이것이다: A(Read·Grep·Glob) + `search` 하나.

Claude Code 에 등록한다. `claude mcp add` 에는 서버 설정 `alwaysLoad` 를 넣는 선택지가 없어 `add-json` 을 쓴다.

```sh
claude mcp add-json hapax '{"type":"stdio","command":"/path/to/hapax","args":["mcp","--corpus","notes"],"alwaysLoad":true}'
```

또는 설정 파일을 만들어 `claude --mcp-config /path/to/mcp.json` 으로 넘긴다. Claude Code 에서 도구 이름은 `mcp__hapax__search` 다.

```json
{
  "mcpServers": {
    "hapax": {
      "command": "/path/to/hapax",
      "args": ["mcp", "--corpus", "notes"],
      "alwaysLoad": true,
      "env": {"HAPAX_CONFIG_DIR": "/path/to/config", "HAPAX_CACHE": "/path/to/cache"}
    }
  }
}
```

- `"alwaysLoad": true`(서버 설정): Claude Code 가 시작할 때 이 서버의 연결을 기다린다(5초 상한). 없으면 첫 요청의 도구 목록에 `search` 가 아직 없을 수 있다. 이 동작은 Claude Code 문서 기준이고 직접 재지 않았다(`claude mcp add-json` 이 값을 저장하는 것만 확인했다). 아래 도구 `_meta` 의 `anthropic/alwaysLoad` 는 도구를 tool search 뒤로 미루지 않게 할 뿐, 시작 때 연결을 기다리게 하지는 않는다.
  - 서버는 `initialize` 에 답하기 전에 분석기를 싣는다. 띄우기부터 `initialize` 답까지 ws 는 3 ms, m·m-mixed(기본값)는 사전 적재로 약 0.1 s 다. 바이너리의 페이지 캐시가 비어 있으면 0.7 s 남짓이다. 둘 다 5초 상한 안이다.
- `env` 는 설정·캐시를 기본 위치에 두지 않을 때만 필요하다.

- `--corpus`·`--arm`·`--k1`·`--b`·`--refresh` 는 `hapax search` 와 같은 뜻이고 서버를 띄울 때 정한다. 에이전트는 바꿀 수 없다. 재색인 분석 스레드 수는 `search` 의 기본값이다.
- 없는 말뭉치나 범위 밖 `--k1`·`--b` 는 띄울 때 오류로 끝난다(종료 1).

도구 설명은 다음 글 그대로다.

| 곳 | 원문 |
|---|---|
| 도구 `search` | 이 노트 폴더를 색인한 BM25 검색이다. 상위 k 개 hit 의 점수, 파일 경로, 줄 범위, 헤딩 경로, snippet 을 낸다. |
| 인자 `query` (문자열, 필수) | 검색할 말 |
| 인자 `k` (정수, 선택) | 받을 hit 수(1–50, 기본 20) |

도구 항목의 `_meta` 에는 Claude Code 가 읽는 값 둘을 넣는다.

- `anthropic/maxResultSizeChars`: `200000` — 선언이 없으면 50,000자를 넘는 결과를 본문 대신 파일로 돌린다. `k` 가 크면 넘을 수 있다.
- `anthropic/alwaysLoad`: `true` — 선언이 없으면 도구가 tool search 뒤로 미뤄져, 첫 호출 전에 `ToolSearch` 한 턴이 든다.

- 결과 글은 같은 선택지의 `hapax search` 사람용 출력과 바이트까지 같다(제어·서식 문자 가리기, 비밀 줄, `--refresh never` 의 경고 줄 포함). `--json`·`--explain` 꼴은 없다.
- 호출마다 말뭉치 설정을 다시 읽고 [신선도](#신선도) 규칙을 `search` 와 같은 코드로 건다. 재색인·stale 안내는 stderr 에 쓰고 stdout 에는 프로토콜만 쓴다.
- 검색 실패(빈 질의, 잘못된 인자, 범위 밖 `k`, 설정·색인 오류)는 `isError: true` 인 도구 결과이고 글에 이유가 있다. 서버는 계속 돈다. 없는 도구는 JSON-RPC 오류 `-32602`, 모르는 메서드는 `-32601` 이다.
- 프로토콜 판은 2025-11-25·2025-06-18 이다. `initialize`·`ping`·`tools/list`·`tools/call` 을 구현하고 알림은 받기만 한다. stdin 이 끝나면 종료 0 이다.
- 요청은 받은 순서로 하나씩 처리한다. 긴 재색인 동안에는 `ping` 에도 답하지 않고, `notifications/cancelled` 로 멈출 수 없다.

## 말뭉치 설정

말뭉치 하나가 설정 파일 하나다. 저장소 밖에 둔다(제외 목록 자체가 사적 정보일 수 있다).

- 위치: `$HAPAX_CONFIG_DIR` → `$XDG_CONFIG_HOME/hapax` → `~/.config/hapax` 아래 `corpora/<이름>.json`
- `name` 은 파일 이름과 같아야 하고 `root` 는 절대 경로여야 한다.

```json
{
  "name": "notes",
  "root": "/path/to/notes",
  "exclude_dirs": ["Archive/"],
  "exclude_if_contains": ["do-not-index"]
}
```

| 칸 | 뜻 |
|---|---|
| `exclude_dirs` | 루트 기준 상대 경로가 이 문자열로 시작하면 뺀다. 문자열 접두라 폴더는 끝에 `/` 를 붙인다 |
| `exclude_if_contains` | 파일 이름이나 본문에 이 문자열이 있으면 통째로 뺀다(ASCII 대소문자 무시) |

읽기 규칙은 [`hapax_core::corpus`](../hapax-core/src/corpus.rs) 다(벤치의 노트 평가와 같다).

- `.md` 정규 파일만 읽는다. 숨김(`.` 으로 시작) 항목은 건너뛰고, 심볼릭 링크는 따라가지 않으며, UTF-8 이 아닌 파일은 건너뛴다. 읽을 수 없는 하위 폴더와 이름이 UTF-8 이 아닌 폴더·파일도 건너뛰고 센다.
- 파일을 읽을 때(색인·hit·touch 확인)는 루트 안의 정규 파일만 연다. 마지막 칸이 링크가 아니어야 하고, 부모 폴더를 정규화한 경로가 루트 아래여야 하며, 연 파일이 확인한 파일과 같아야(dev, ino) 한다. 걷기 뒤 링크로 바뀐 파일·폴더는 읽지 않는다. hit 라면 `"stale": true`, snippet 은 빈 문자열, 범위는 `null` 이다.
- manifest 의 경로가 평범한 상대 경로가 아니거나(`..`·절대 경로) 루트가 설정과 다르면 쓸 수 없는 manifest 로 본다.
- 색인되는 글은 파일 이름(확장자 뺀 것) 한 줄과 본문이다. BOM 은 떼고, 비밀 줄(아래)은 뺀다.

### 비밀 줄

CLI 는 core 의 줄 판정(`looks_secret`: 열쇠 낱말 + 숫자·영문자가 섞인 20자 이상 토큰, PEM 머리)에 규칙을 더해 본다
([`src/secret.rs`](src/secret.rs), 판 3).

- **토큰**은 ASCII 영숫자와 `_-+/=.%` 가 이어진 것이다. **조각**은 토큰을 `/`·`=` 로 다시 자른 것이다(`?`·`&`·`#`·`:` 는
  이미 토큰을 끊는다).
- **경로 꼴 토큰**은 `/`·`./`·`../` 로 시작하거나 `://` 를 담은 토큰이다(`~/a`·`https://a` 의 토큰은 `/` 로 시작한다).
- **값**은 경로 꼴 토큰이면 조각마다, 아니면 토큰 전체다. 경로·URL 을 통째로 면제하지 않고 조각마다 본다. base64 는
  `/`·`=` 를 담으므로 토큰 전체로 본다.
- **전환 비율**은 영숫자에서 문자 부류(대문자·소문자·숫자)가 바뀌는 횟수를 `(영숫자 길이 − 1)` 로 나눈 것이다. 무작위
  키 값은 0.55–0.65, CamelCase 식별자·kebab 제목·날짜 붙은 파일 이름은 0.35 이하다.

다음 가운데 하나면 비밀 줄이다.

| 규칙 | 걸리는 줄 |
|---|---|
| core | `looks_secret` |
| 무작위 조각 | 영숫자 24자 이상, 대·소문자·숫자가 다 있고 전환 비율 0.45 이상인 조각이 있다. 경로 꼴이 아닌 토큰은 토큰 전체도 본다. 줄에서 차지하는 몫은 따지지 않는다 |
| 같은 줄 라벨 | 열쇠 낱말과, 숫자·영문자가 섞인 20자 이상 값(파일 이름 꼴 `.` + 영문자 1–5자로 끝나는 것은 뺀다)이 같은 줄에 있다 |
| 맨 값 | 줄 머리의 마크다운 기호·앞뒤 따옴표·백틱을 뗀 줄 전체가 경로 꼴이 아닌 토큰 하나이고, 20자 이상, 숫자·영문자 혼합, 파일 이름 꼴이 아니며, 소문자 16진만으로 된 것(커밋 해시)이 아니다 |
| 윗줄 라벨 | 빈 줄·코드 펜스 줄을 2줄까지 건너뛴 가장 가까운 윗줄에 열쇠 낱말이 있고, 이 줄의 가장 긴 값이 20자 이상이며 공백 아닌 글자의 50% 이상이다 |

열쇠 낱말은 CLI 규칙(같은 줄·윗줄 라벨)에만 쓴다. core 의 열쇠 낱말은 core 판정이 따로 본다.

- 영문은 낱말 경계로 맞춘다(앞뒤가 ASCII 영숫자가 아니다, 대소문자 무시, `_`·`-` 는 띄어쓰기로 본다):
  `password` `passwd` `passphrase` `secret` `token` `api_key` `apikey` `access_key` `credential` `credentials` `bearer`
  `authorization` `private key` `client key` `client secret` `client id` `key`. 그래서 `API_KEY`·`client-secret` 은
  걸리고 `tokenizer`·`secretary`·`keyboard`·`monkey` 는 걸리지 않는다.
- 한국어는 부분 문자열로 맞춘다: `비밀번호` `비밀 키` `비밀키` `토큰` `시크릿` `인증키` `인증 키` `액세스 키` `엑세스 키`
  `클라이언트 키` `클라이언트 ID` `개인 키` `API 키` `API키` `앱 키` `앱키`. `키` 하나는 띄어쓰기로 자른 낱말 전체가
  `키` 나 `키:` 일 때만 친다(`키워드`·`스키마` 는 아니다).

- 판정은 (파일 이름 줄 + 본문 줄)에 건다. 색인 글, snippet 창, 헤딩 경로가 같은 판정을 쓴다. 그래서 snippet 에서 숨긴 줄의
  낱말은 색인에도 없고, 비밀 값으로 질의해 그런 줄이 "있다"를 알아낼 수 없다.
- 파일 이름 줄 자체에는 core 판정만 건다. 이름은 hit 의 `path` 로 어차피 나가므로, 색인에서 빼면 막는 것 없이 이름으로
  찾지 못하게만 된다. 첫 본문 줄의 문맥(라벨)으로는 쓴다.
- 값을 가리지(mask) 않고 줄을 통째로 뺀다. snippet 이 원본 바이트 `[s, e)` 그대로여야 하기 때문이다.
- 노트 말뭉치 셋에서 core 판정 밖으로 더 빠지는 줄은 줄의 0.06–0.22%, 글 바이트의 0.10–0.54% 다. 경로·URL·커밋
  해시 줄은 무작위 조각이 없으면 남는다([results/w2-cli.md](../../results/w2-cli.md)).
- 판정 규칙의 판(`secret_rules`)과 core 읽기 규칙의 판(`read_rules`)을 manifest 에 적는다. 다르면 분석이 바뀐 것처럼
  다룬다(아래 "신선도").

## 캐시

`$HAPAX_CACHE` → `$XDG_CACHE_HOME/hapax` → `~/.cache/hapax` 아래 `corpora/<이름>/` 에 둔다.

| 파일 | 내용 |
|---|---|
| `index-<arm>.idx` | `hapax-core` 색인(arm 마다 따로) |
| `manifest-<arm>.json` | manifest 형식 판, 걸어 본 모든 `.md` 후보(제외된 것 포함)의 (상대 경로, 크기, mtime ns), 색인된 문서마다 원본 파일 바이트의 sha256·색인한 글(비밀 줄을 뺀 글)의 sha256·뺀 줄 수, 설정 파일 sha256, 분석 fingerprint, 읽기 규칙 판 둘, 색인 헤더 체크섬, 만든 시각 |
| `.lock` | 재색인 잠금 |

- 색인과 manifest 는 임시 파일 → fsync → rename 으로 쓴다. 색인을 먼저, manifest 를 나중에 쓴다.
- 유닉스에서 말뭉치 캐시 폴더는 0700, 색인·manifest·`.lock`·임시 파일은 0600 이다. 색인에는 노트의 모든 낱말이 있다. 이미 있던 폴더·잠금 파일은 열 때 좁힌다. 좁히지 못하면(소유자가 다르면) stderr 에 경고 한 줄을 남기고 계속한다.
- 공유 캐시(여러 사용자가 한 캐시 폴더를 쓰는 것)는 지원하지 않는다.
- 재색인을 시작할 때(배타 잠금 아래) 쓰다가 죽은 프로세스가 남긴 임시 파일 `.*.tmp-*` 를 지운다.
- 재색인은 `.lock` 에 배타 잠금(`File::lock`)을 잡고 한다. 동시에 부른 다른 프로세스는 잠금을 기다린 뒤 다시 확인하므로, 이미 고쳐졌으면 또 만들지 않는다.
- 색인 헤더의 말뭉치 fingerprint 는 CLI 가 정한다: 문서마다 `u64 id 길이 ‖ id ‖ sha256(색인한 글)` 을 이은 것의 sha256 이다. 병합할 때 옮기는 문서의 글을 다시 읽지 않고도 같은 값을 내려는 것이다(전체 재색인도 같은 정의를 쓴다).
- manifest 형식 판이 지금 코드와 다른 manifest(이전 판이 쓴 것)는 쓸 수 없는 것으로 본다. 업그레이드 직후의 동작은 아래 "신선도"의 7 이다.
- 읽는 쪽은 manifest·색인을 읽는 동안 공유 잠금을 쥔다. 그래서 두 rename 사이의 어긋난 짝을 읽지 않는다.

## 신선도

불변조건은 **조용히 낡은 결과는 없다**이다.

1. 질의마다 공유 잠금을 잡고 루트를 다시 걸어 (경로, 크기, mtime)을 manifest 와 맞춘다. stat 만 하고 파일은 읽지 않는다.
2. 다음 가운데 하나라도 있으면 낡은 것이다.
   - 설정 sha256 이 다르다.
   - 분석 fingerprint 가 다르다.
   - 읽기 규칙 판(`read_rules`·`secret_rules`)이 지금 코드와 다르다.
   - 파일이 더해졌다·바뀌었다(크기나 mtime)·지워졌다.
   - 걷기에서 건너뛴 폴더·이름 수(읽을 수 없는 하위 폴더, UTF-8 이 아닌 이름)가 다르다.
   - manifest 의 `index_checksum` 이 색인 헤더와 다르다(짝이 깨졌다).
3. `--refresh auto`(기본): 낡았거나 색인이 없으면 다시 만든 뒤 검색한다. stderr 에 한 줄을 남기고 JSON 에 `"refreshed": true` 와 `"refresh_kind"` 를 넣는다.
   - **병합**(`"merge"`): 이전 색인을 쓸 수 있으면(짝 체크섬, 분석 fingerprint, 설정 sha256, 읽기 규칙 판 둘, manifest 형식 판이 모두 같다) 크기·mtime 이 바뀐 후보와 새 후보만 읽는다. stat 이 그대로인 파일과 원본 sha256 이 그대로인 파일(이때는 비밀 줄 판정도 하지 않는다)은 이전 색인의 문서를 그대로 옮기고, 나머지만 분석해 이전 색인과 단어마다 합친다. 결과는 `hapax index --full` 과 바이트가 같다. **단, 크기·mtime 이 같은 파일은 내용·읽기 가능 여부도 같다고 본다**(1 의 신선도 판정과 같은 가정). 이 가정이 깨지는 경우는 아래 "한계"에 있다. 병합이 오류를 내면(이전 색인이 깨졌다 등) 같은 잠금 아래서 전체 재색인하고 stderr 에 그 까닭을 한 줄 남긴다.
   - **`hapax index`**(옵션 `--full` 없음)도 병합하지만 stat 을 믿지 않는다. 제외 폴더 밖의 모든 후보를 읽어 원본 sha256 을 manifest 와 견주고, 같으면 이전 문서를 옮기고 다르면 분석한다. 읽지 못한 파일은 전체 재색인처럼 읽기 실패로 센다. 그래서 결과는 stat 과 상관없이 `hapax index --full` 과 바이트·manifest 가 같다. `auto` 가 놓친 변경을 고치는 명령이다. 모든 파일을 읽는 값은 [results/w2-cli.md](../../results/w2-cli.md) 의 "증분 재색인"에 있다.
   - **전체**(`"full"`): 이전 색인을 쓸 수 없으면(없음, 짝이 깨짐, 설정·분석·판이 바뀜) 모든 문서를 다시 분석한다.
   - 바뀐 파일이 많아도 병합한다(기준 수가 없다). 병합은 바뀐 파일 수에 비례해 느려지고, A 에서 파일의 절반을 고쳐도 전체 재색인보다 짧았다. 거의 모두(98%)를 고치면 전체보다 7–8% 길다(이전 색인을 모두 디코딩해 버린다). 그 손해를 피하려고 내용으로 세는 기준을 두면 바뀌지 않은 파일을 다시 읽어야 하고, stat 으로 세는 기준은 폴더 전체를 touch 한 뒤 하나를 고친 경우에 병합(A 에서 ws 0.73 s, M 0.62 s) 대신 전체(4.1 s, 6.3 s)를 고른다. 그래서 두지 않았다. 늘 전체로 만들려면 `hapax index --full` 이다. [results/w2-cli.md](../../results/w2-cli.md) 의 "증분 재색인".
   - **내용이 그대로인 stat 변경(touch)** 은 재색인하지 않는다(`"touch"`). 추가·삭제가 없고 설정·분석·판이 같을 때, 크기·mtime 이 바뀐 후보만 읽어 원본 sha256 을 manifest 와 견준다. 모두 같으면 배타 잠금 아래서 manifest 의 (크기, mtime)만 원자적으로 고친다. 색인과 `index_checksum` 은 그대로이고, `"refreshed": false` 이며, stderr 에 한 줄을 남긴다. 제외 폴더 아래 파일의 touch 도 그렇다. 내용 제외·UTF-8 아님·읽기 실패로 빠졌던 파일의 stat 변경은 판단이 바뀔 수 있어 재색인한다.
4. `--refresh never`: 옛 색인으로 검색하고 JSON 에 `"index_stale": {"added", "changed", "removed", "skipped"}` 를 넣는다. 사람용 출력은 맨 위에 경고 줄을 낸다.
   - 옛 색인을 쓸 수 없으면 오류로 끝낸다. 색인이 없거나, 짝이 깨졌거나, 분석이나 읽기 규칙 판이 바뀌었거나, manifest 형식 판이 다른(업그레이드 직후) 경우다. 그 색인의 문서 번호를 지금 파일과 대응할 수 없거나, 지금 규칙이라면 빠졌을 줄이 색인에 남아 있을 수 있어서다. 오류 메시지는 `hapax index …` 와 `--refresh auto` 를 안내한다.
   - 설정이 바뀌어도 오류다. 바뀐 제외 규칙이 옛 색인에는 효력이 없기 때문이다.
   - touch 만 있으면 같은 방법으로 내용을 확인해 최신으로 본다(`index_stale` 은 `null`). never 는 manifest 를 고치지 않는다. 그래서 그 파일들을 질의마다 다시 읽어 sha256 을 구한다. 폴더 전체를 건드린 뒤(`git checkout`, `rsync -t`, 백업 복원)라면 질의마다 그만큼 느리다. `--refresh auto` 질의 한 번이나 `hapax index` 한 번이면 정리된다. stderr 안내도 이렇게 말한다.
5. **hit 마다** 지금 설정의 제외 규칙을 다시 건다. 상대 경로가 제외 폴더 아래이거나, 지금 파일(이름 포함)에 제외 문자열이 있으면 그 hit 는 내지 않고 응답의 `filtered` 에 센다. 그래서 hit 가 k 개보다 적을 수 있다.
6. **hit 마다** 원본 파일을 다시 읽어 sha256 을 manifest 와 견준다. 다르거나 파일이 없으면 그 hit 에 `"stale": true` 를 단다. 크기·mtime 이 그대로인 수정(같은 길이로 고치고 mtime 을 되돌린 경우)도 여기서 잡는다. snippet 은 지금 파일에서 내고, 파일이 없으면 빈 문자열이다.
   - `stale` 인 hit 의 파일 크기·mtime 이 manifest 와 같으면 `auto` 재색인으로는 고쳐지지 않는다(1 은 stat 만 본다). 그때는 stderr 에 `hapax index --corpus <이름> --arm <arm>` 안내를 응답마다 한 줄 낸다. JSON 은 바뀌지 않는다.
7. **업그레이드 직후**: manifest 형식 판이 다른 manifest(이전 판이 쓴 것, 지금은 판 1)를 만나면 `auto` 질의와 `hapax index` 는 한 번 전체 재색인한다(`"refresh_kind": "full"`). `--refresh never` 는 위 4 처럼 안내가 붙은 오류로 끝난다. 그래서 `never` 만 쓰는 쪽은 업그레이드 뒤 `auto` 질의나 `hapax index` 를 한 번 해야 한다. `hapax status` 는 그 arm 을 "색인 없음"이 아니라 "쓸 수 없음: manifest 를 쓸 수 없다 … 형식 판 1 …"으로 보인다.

## 응답 (`--json`)

한 줄 JSON 이고 개행까지 64 KiB 이하다. hit 가 있었으면 첫 hit 는 늘 남긴다.

1. 넘으면 뒤쪽 hit 를 버리고 `"truncated": true` 로 표시한다.
2. 첫 hit 하나도 들어가지 않으면(`--explain` 과 단어가 아주 많은 질의), 모든 hit 의 `explain` 을 `null` 로 하고 `"explain_dropped": true` 로 표시한 뒤 1 을 다시 한다. explain 은 hit 마다 질의 단어 수만큼이라 크기가 거의 같아, 첫 hit 의 explain 이 안 들어가면 다른 hit 의 explain 도 넣을 수 없다.
3. 그래도 첫 hit 가 안 들어가면 오류로 끝낸다(종료 1, stdout 은 비어 있다). hit 가 있었는데 빈 `hits` 를 내지 않는다.

```json
{"corpus":"notes","snapshot":"<manifest sha256 앞 16자>","arm":"m-mixed","k1":0.9,"b":0.4,"query":"…",
 "refreshed":false,"refresh_kind":null,"index_stale":null,"took_ms":12.3,"truncated":false,"explain_dropped":false,"filtered":0,
 "hits":[{"id":"n…","path":"/path/to/notes/a/b.md","heading_path":["H1","H2"],"byte_range":[s,e],"line_range":[s,e],
          "score":7.12,"snippet":"…","stale":false,"explain":null}]}
```

| 칸 | 뜻 |
|---|---|
| `snapshot` | manifest sha256 앞 16자. 같으면 같은 색인·파일 목록이다 |
| `refreshed` | 이번 호출에서 재색인했다(`auto`). touch 만 고친 경우는 `false` 다 |
| `refresh_kind` | 이번 호출에서 캐시를 고친 방법. `"merge"`(바뀐 파일만 분석해 병합), `"full"`(모두 다시 분석), `"touch"`(내용이 그대로라 manifest 의 크기·mtime 만 고침), 고치지 않았으면 `null`. `refreshed` 는 `merge`·`full` 일 때만 `true` 다 |
| `index_stale` | 말뭉치 수준의 낡은 정도 `{added, changed, removed, skipped}`. `--refresh never` 로 낡은 색인을 썼을 때만 있고 아니면 `null` |
| `truncated` | 64 KiB 상한 때문에 뒤쪽 hit 를 버렸다 |
| `explain_dropped` | `--explain` 을 받았지만 첫 hit 하나도 explain 과 함께 64 KiB 에 들어가지 않아, 모든 hit 의 `explain` 을 `null` 로 했다. `--explain` 이 없으면 늘 `false` |
| `filtered` | 검색 엔진이 낸 hit 가운데 지금 설정의 제외 규칙에 걸려 내지 않은 수(신선도 5). hit 가 k 개보다 적을 때 "맞는 문서가 적다"와 "걸러졌다"를 가른다 |
| `hits[].stale` | 그 hit 의 파일이 색인 뒤 바뀌었거나 없거나 읽을 수 없다(hit 단위 sha256) |
| `path` | 절대 경로(manifest 의 루트 + 상대 경로) |
| `byte_range` | 원본 파일 바이트 반열린 구간 `[s, e)`. snippet 창을 가리킨다. 잘린 긴 줄이면 `…` 를 뺀 부분이다 |
| `line_range` | 1부터 세는 닫힌 구간. snippet 창의 첫 줄과 끝 줄 |
| `heading_path` | 창 시작 줄과 그 위의 헤딩 스택(ATX·setext). 헤딩마다 200자, 전체 1 KiB 이하 |
| `snippet` | 원본 바이트 `[s, e)` 그대로다(가운데 줄 끝 `\n`·`\r\n` 포함). 320자(char) 이하다 |

- snippet 이 빈 경우는 셋이다: 빈 파일, 비밀처럼 보이는 줄만 있는 파일, 지금 없거나 UTF-8 이 아닌 파일. 그때 `byte_range`·`line_range` 는 `null` 이다.
- `--explain` 의 `contribution` 을 질의 단어 순서로 더하면 `score` 다. 엔진과 같은 함수·같은 순서로 계산하므로 프로세스 안에서는 비트까지 같다.
- 사람용 출력(기본)은 hit 마다 `점수  경로:시작줄-끝줄  [H1 › H2]` 한 줄과 들여 쓴 snippet 이다. 경로·헤딩·snippet 의 제어 문자(`\n`·`\t` 를 뺀 C0·C1·DEL)는 `cat -v` 꼴(`^[`, `^?`, `M-^[`)로 바꿔 쓴다. 노트에 든 터미널 이스케이프가 화면을 바꾸지 못하게 하려는 것이다. 유니코드 서식 문자(일반 범주 `Cf`: 양방향 제어, 제로폭 문자, BOM 등)는 `\u{202e}` 꼴로 바꾼다. 경로·글이 뒤집혀 보이거나 보이지 않는 글자가 숨지 않게 하려는 것이다. JSON 은 글을 바꾸지 않는다(serde 가 이스케이프한다).

### snippet 창

1. **줄 나누기**: 원본 파일을 줄로 나눈다.
   - 맨 앞 BOM 은 어느 줄에도 들지 않는다.
   - `\n` 앞의 `\r` 하나는 줄 끝(CRLF)이다.
   - 마지막 줄에 개행이 없어도 한 줄이다.
2. **창**: 비밀처럼 보이지 않는 이어진 줄들로, 320자 이하인 것이다. 비밀처럼 보이는 줄은 창에 넣지 않고 출력하지도 않는다.
3. **점수**: 같은 분석기로 줄마다 분석해, 창에 든 서로 다른 질의 단어의 idf 합이다. 가장 큰 창을 고르고, 동점이면 앞쪽 창이다.
   - 후보는 일치하는 줄에서 시작해 320자 안에서 아래로 가장 길게 늘인 창이다.
   - 일치하지 않는 줄로 시작하는 창에는 늘 같은 점수 이상인 후보(그 첫 일치 줄에서 시작하는 창)가 있다. 그래서 빼도 최고 점수는 같다.
   - 이렇게 고르면 창이 첫 일치 줄에서 시작하고, 헤딩 경로도 그 줄의 것이 된다.
4. **긴 줄**: 320자를 넘는 한 줄은 첫 일치 단어 주변 320자(`…` 포함)로 자르고, 자른 쪽에 `…` 를 붙인다.
   - ws 는 토큰 경계로 첫 일치를 찾는다.
   - M·M-mixed 는 공백으로 자른 조각을 그 arm 의 분석기로 문맥 없이 분석해 찾는다(근사).
5. **일치 없음**: 본문에 일치가 없으면(파일 이름에서만 맞은 경우) 본문 첫 창을 낸다.

### 헤딩 경로

- ATX 헤딩: `#`–`######`, 들여쓰기 3칸까지, `#` 뒤에 공백·탭이나 줄 끝.
- setext 헤딩: 한 줄 문단 바로 아래의 `=` 줄(1단계)이나 `-` 줄(2단계). 글 줄 앞은 문서 처음·빈 줄·헤딩·펜스·주석이어야 하고, 목록 항목·인용·들여쓴 코드 줄은 글 줄이 아니다.
- 코드 펜스(``` · ~~~) 안과 HTML 주석(`<!--` 로 시작하는 줄부터 `-->` 가 든 줄까지) 안의 줄은 헤딩이 아니다.
- YAML frontmatter(첫 줄 `---` 부터 다음 `---` 까지)도 헤딩을 찾는 대상이 아니다. 닫히지 않으면 frontmatter 가 아니다. 닫는 `---` 는 setext 밑줄이 아니다.
- 헤딩 글 하나는 200자, 경로 전체는 1 KiB(UTF-8)로 자르고 자른 끝에 `…` 를 붙인다. 아주 긴 헤딩 하나가 64 KiB 응답에서 hit 를 모두 밀어내지 않게 하려는 것이다.
- 비밀 줄인 헤딩은 경로에 넣지 않는다.

## `hapax index --json`

재색인 보고서 한 줄 JSON 이다. 칸 이름은 검색 응답과 맞춘다(`refresh_kind`). `hapax search --timings`(측정용, 숨김)가 stderr 에 내는 줄에도 그 호출에서 재색인했으면 같은 보고서가 `refresh` 로 실린다.

| 칸 | 뜻 |
|---|---|
| `corpus`, `arm` | 말뭉치 이름, arm |
| `refresh_kind` | `"merge"`(내용 기준 병합) 또는 `"full"`(모두 다시 분석: `--full`, 이전 색인을 쓸 수 없을 때, 병합이 실패했을 때) |
| `fallback` | 병합하려다 실패해 전체 재색인으로 넘어갔으면 그 까닭, 아니면 `null` |
| `docs` | 색인된 문서 수 |
| `analyzed` | 이번에 분석한 문서 수. 전체면 `docs`, 병합이면 내용이 바뀌었거나 새로 생긴 문서 |
| `files` | 걸어 본 `.md` 후보 수(제외된 것 포함) |
| `read_files` | 읽은 후보 수. `hapax index` 는 병합이든 전체든 제외 폴더 밖의 모든 후보다(`auto` 병합은 크기·mtime 이 바뀌었거나 새로 생겼거나 이전에 색인되지 않았던 후보) |
| `counts` | manifest 의 `counts` 와 같다: 제외(`excluded_by_dir`·`excluded_by_content`), 뺀 비밀 줄(`redacted_lines`·`redacted_lines_extra`), 건너뛴 것(`skipped_*`) |
| `index_bytes`, `manifest_bytes` | 쓴 색인·manifest 크기 |
| `threads` | 분석 스레드 수 |
| `walk_ms` | 배타 잠금 아래 걷기 |
| `read_ms` | 읽기·원본 sha256·비밀 줄 판정(원본 sha256 이 이전과 같은 후보는 판정하지 않는다) |
| `open_ms` | 이전 색인 열기(체크섬 확인 포함). 병합만, 아니면 0 |
| `analyze_ms` | 분석·누적(분석 스레드와 누적 한 스레드가 겹친다) |
| `merge_ms` | 이전 포스팅과 새 포스팅을 단어마다 합쳐 다시 부호화하고 사전을 만든 시간. 병합만, 아니면 0 |
| `write_ms` | 색인 정렬·사전·쓰기·fsync 와 manifest 쓰기(`merge_ms` 는 뺀다) |
| `total_ms` | 걷기부터 manifest 쓰기까지 |
| `snapshot` | 새 manifest sha256 앞 16자(검색 응답의 `snapshot` 과 같다) |

## 한계

- 신선도는 (크기, mtime)으로 본다. 크기와 mtime 을 그대로 둔 수정과 읽기 권한만 바꾼 것은 말뭉치 수준에서 놓친다.
  - 생기는 길: mtime 을 보존하며 같은 크기로 쓰는 도구(`touch -r`, `cp -p`, `rsync -t`, 백업 복원), mtime 단위가 거친 파일 시스템(같은 크기로 아주 가깝게 두 번 쓰면 둘째 쓰기의 mtime 이 첫째와 같을 수 있다), 권한 변경.
  - `auto` 병합도 그런 파일을 읽지 않는다. 그래서 다른 파일이 바뀌어 재색인해도 **그 파일의 크기·mtime 이 바뀔 때까지 남는다.** 새 내용으로는 검색되지 않는다.
  - 그 파일이 hit 로 나오면 hit 단위 sha256 확인이 `"stale": true` 를 달고 stderr 에 `hapax index` 를 안내한다(신선도 6). 나오지 않는 hit 는 잡지 못한다.
  - `hapax index` 가 고친다(모든 파일을 읽어 내용으로 견준다).
- `--refresh never` 도 공유 잠금을 잡는다. 다른 프로세스가 재색인 중(배타 잠금)이면 끝날 때까지 기다린다.
- 걷는 동안 잰 (크기, mtime)을 기록한 뒤 파일을 읽는다. 그 사이에 바뀐 파일은 다음 질의가 낡았다고 보고 다시 만든다.
- M·M-mixed(기본값)의 사전(ko-dic)은 바이너리에 실려 있다(lindera `embed-ko-dic`). 그 페이지가 페이지 캐시에 없으면 적재가 약 80 MB 를 디스크에서 읽어 0.09 s 에서 0.67–0.77 s 가 된다(major page fault 657–691). 병합·검색과 무관하고 `--refresh never` 질의도 같다. 그래서 기본값으로는 설치·재부팅 뒤 첫 질의가 A 에서 1초를 넘는다(1.05–1.08 s). 고치지 않았다. 수치는 [results/w2-cli.md](../../results/w2-cli.md) 의 "M 분석기 적재 꼬리"와 [results/w3-vault-lock.md](../../results/w3-vault-lock.md) 의 "사전 적재 꼬리".
- M-mixed 의 snippet 은 M 보다 느리다. hit 파일의 줄을 다시 분석하는데 M-mixed 분석이 더 무겁다(A 에서 snippet p95 0.62–0.65 s 대 0.45–0.46 s, 두 회차). 1회 왕복 p95 의 대부분이 이것이다. 파일을 고친 뒤 첫 질의는 병합 위에 이 snippet 이 더해져 질의에 따라 1 s 를 넘는다(맨 위). 고치지 않았다.
- 병합도 색인 파일 하나를 통째로 다시 쓴다(바뀐 단어만 덧쓰지 않는다). 그래서 병합 시간은 바뀐 파일 수보다 색인 크기(단어 수·포스팅 바이트)를 따른다. 큰 말뭉치에서 1초를 넘으면 오버레이(작은 보조 색인)를 다시 본다.
- 말뭉치는 한 번에 하나다. 여러 말뭉치의 통계 합산은 3주 차 범위다.
- 색인 파일은 이 프로그램이 쓴 것만 믿는다(`hapax-core` README 의 "신뢰 범위").
- 비밀 줄 판정은 줄 단위다. 다음은 막지 못한다.
  - 라벨 없는 소문자 16진 키. 대소문자가 섞이지 않아 무작위 조각이 아니고, 맨 값 규칙도 커밋 해시를 남기려고 16진만으로
    된 토큰은 뺀다.
  - 라벨 없이 문장 안에 있는 값 가운데 24자보다 짧거나 대문자·소문자·숫자 가운데 한 부류가 빠진 것. 줄에 그 값만
    있으면 맨 값 규칙이 잡지만, 숫자 없는 영문자만으로 된 값은 그것도 아니다.
  - 여러 줄에 걸친 값. PEM 본문(머리 줄만 걸린다)이나 줄 바꿈된 JWT 의 이어지는 줄은 한 줄씩 보면 평범할 수 있다.
  - 라벨에서 3줄 넘게 떨어진 값, 낱말 경계가 맞지 않는 열쇠 낱말(`mytoken` 등) 아래의 값.
  - 파일 이름에 든 토큰. hit 의 `path` 는 그대로 나가고, 파일 이름 줄도 색인된다(core 판정에 걸리지 않으면).
  - 반대로 무작위로 보이는 평범한 값(문서 ID 가 든 URL 등)과 영문 낱말 `key` 가 든 줄 근처의 긴 값은 빠질 수 있다.
