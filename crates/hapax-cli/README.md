# hapax-cli

에이전트가 셸에서 부르는 검색 CLI `hapax` 다. 데몬 없이 바이너리 하나와 말뭉치별 색인 파일로 돈다. 엔진은 [`hapax-core`](../hapax-core) 이고 tantivy 에 기대지 않는다.

첫 소비자(에이전트)의 요구에 맞췄다.

- 1초 안에 답한다(새 프로세스 1회 왕복).
- **조용히 낡은 결과를 주지 않는다.** 질의마다 폴더를 stat 해 색인과 맞추고, hit 마다 원본 파일을 다시 확인한다.
- hit 에 절대 경로·줄 범위·헤딩 경로·짧은 snippet 이 있어 그 줄만 열어 보면 된다.
- 말뭉치를 이름으로 고른다.

## 쓰기

```sh
hapax search <질의> --corpus <이름> [--json] [-k 20] [--arm ws|m] [--k1 0.9 --b 0.4] [--refresh auto|never] [--explain]
hapax index  --corpus <이름> [--arm ws|m] [--threads 4] [--json]   # 무조건 다시 색인
hapax status --corpus <이름> [--json]                              # arm 마다 색인 유무·문서 수·낡은 정도·색인 시각
```

| 인자 | 기본값 | 뜻 |
|---|---|---|
| `--arm` | `ws` | 분석. `ws` 는 어절(tantivy `default` 와 같은 토큰 열), `m` 은 형태소(lindera ko-dic, Nori 기본값) |
| `--k1`, `--b` | 0.9, 0.4 | BM25 매개변수 |
| `-k` | 20 | hit 수. 1–50 이고 넘으면 오류다 |
| `--refresh` | `auto` | 낡은 색인을 어떻게 다룰지(아래 "신선도") |
| `--explain` | 끔 | hit 마다 질의 단어별 `{term, count, df, idf, tf, contribution}` |

기본값을 고른 근거:

- **ws**: 노트 파일럿(질의 20개)에서 ws 가 M 보다 높았다. nDCG@10 은 0.721 대 0.612 이고, M − ws 의 95% CI 는 [−0.214, −0.009], p 는 0.056 으로 경계선이다([results/w1-vault-pilot.md](../../results/w1-vault-pilot.md)). 사전을 싣지 않아 새 프로세스 지연에도 유리하다.
- **(0.9, 0.4)**: MIRACL-ko 에서 두 arm 모두 (1.2, 0.75)보다 유의하게 나았다([results/w2-engine-core.md](../../results/w2-engine-core.md)).

종료 코드: 성공 0, 오류 1(메시지는 stderr), 인자 오류 2.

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

- `.md` 정규 파일만 읽는다. 숨김(`.` 으로 시작) 항목은 건너뛰고, 심볼릭 링크는 따라가지 않으며, UTF-8 이 아닌 파일은 건너뛴다.
- 색인되는 글은 파일 이름(확장자 뺀 것) 한 줄과 본문이다. BOM 은 떼고, 비밀처럼 보이는 줄은 뺀다.

## 캐시

`$HAPAX_CACHE` → `$XDG_CACHE_HOME/hapax` → `~/.cache/hapax` 아래 `corpora/<이름>/` 에 둔다.

| 파일 | 내용 |
|---|---|
| `index-<arm>.idx` | `hapax-core` 색인(arm 마다 따로) |
| `manifest-<arm>.json` | 걸어 본 모든 `.md` 후보(제외된 것 포함)의 (상대 경로, 크기, mtime ns), 색인된 문서마다 원본 파일 바이트의 sha256, 설정 파일 sha256, 분석 fingerprint, 색인 헤더 체크섬, 만든 시각 |
| `.lock` | 재색인 잠금 |

- 색인과 manifest 는 임시 파일 → fsync → rename 으로 쓴다. 색인을 먼저, manifest 를 나중에 쓴다.
- 재색인은 `.lock` 에 배타 잠금(`File::lock`)을 잡고 한다. 동시에 부른 다른 프로세스는 잠금을 기다린 뒤 다시 확인하므로, 이미 고쳐졌으면 또 만들지 않는다.
- 읽는 쪽은 manifest·색인을 읽는 동안 공유 잠금을 쥔다. 그래서 두 rename 사이의 어긋난 짝을 읽지 않는다.

## 신선도

불변조건은 **조용히 낡은 결과는 없다**이다.

1. 질의마다 루트를 다시 걸어 (경로, 크기, mtime)을 manifest 와 맞춘다. stat 만 하고 파일은 읽지 않는다.
2. 다음 가운데 하나라도 있으면 낡은 것이다.
   - 설정 sha256 이 다르다.
   - 분석 fingerprint 가 다르다.
   - 파일이 더해졌다·바뀌었다(크기나 mtime)·지워졌다.
   - manifest 의 `index_checksum` 이 색인 헤더와 다르다(짝이 깨졌다).
3. `--refresh auto`(기본): 낡았거나 색인이 없으면 다시 만든 뒤 검색한다. stderr 에 한 줄을 남기고 JSON 에 `"refreshed": true` 를 넣는다.
4. `--refresh never`: 옛 색인으로 검색하고 JSON 에 `"stale": {"added", "changed", "removed", "config"}` 를 넣는다. 사람용 출력은 맨 위에 경고 줄을 낸다.
   - 옛 색인을 쓸 수 없으면 오류로 끝낸다. 색인이 없거나, 짝이 깨졌거나, 분석이 바뀐 경우다. 그 색인의 문서 번호를 지금 파일과 대응할 수 없어서다.
5. **hit 마다** 원본 파일을 다시 읽어 sha256 을 manifest 와 견준다. 다르거나 파일이 없으면 그 hit 에 `"stale": true` 를 단다. 크기·mtime 이 그대로인 수정(같은 길이로 고치고 mtime 을 되돌린 경우)도 여기서 잡는다. snippet 은 지금 파일에서 내고, 파일이 없으면 빈 문자열이다.

## 응답 (`--json`)

한 줄 JSON 이고 개행까지 64 KiB 이하다. 넘으면 뒤쪽 hit 를 버리고 `"truncated": true` 로 표시한다.

```json
{"corpus":"notes","snapshot":"<manifest sha256 앞 16자>","arm":"ws","k1":0.9,"b":0.4,"query":"…",
 "refreshed":false,"stale":null,"took_ms":12.3,"truncated":false,
 "hits":[{"id":"n…","path":"/path/to/notes/a/b.md","heading_path":["H1","H2"],"byte_range":[s,e],"line_range":[s,e],
          "score":7.12,"snippet":"…","stale":false,"explain":null}]}
```

| 칸 | 뜻 |
|---|---|
| `path` | 절대 경로(manifest 의 루트 + 상대 경로) |
| `byte_range` | 원본 파일 바이트 반열린 구간 `[s, e)`. snippet 창을 가리킨다. 잘린 긴 줄이면 `…` 를 뺀 부분이다 |
| `line_range` | 1부터 세는 닫힌 구간. snippet 창의 첫 줄과 끝 줄 |
| `heading_path` | 창 시작 줄과 그 위의 ATX 헤딩 스택 |
| `snippet` | 원본 바이트 `[s, e)` 그대로다(가운데 줄 끝 `\n`·`\r\n` 포함). 320자(char) 이하다 |

- snippet 이 빈 경우는 셋이다: 빈 파일, 비밀처럼 보이는 줄만 있는 파일, 지금 없거나 UTF-8 이 아닌 파일. 그때 `byte_range`·`line_range` 는 `null` 이다.
- `--explain` 의 `contribution` 을 질의 단어 순서로 더하면 `score` 다. 엔진과 같은 함수·같은 순서로 계산하므로 프로세스 안에서는 비트까지 같다.
- 사람용 출력(기본)은 hit 마다 `점수  경로:시작줄-끝줄  [H1 › H2]` 한 줄과 들여 쓴 snippet 이다.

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
   - M 은 공백으로 자른 조각을 문맥 없이 분석해 찾는다(근사).
5. **일치 없음**: 본문에 일치가 없으면(파일 이름에서만 맞은 경우) 본문 첫 창을 낸다.

### 헤딩 경로

- ATX 헤딩만 본다: `#`–`######`, 들여쓰기 3칸까지, `#` 뒤에 공백·탭이나 줄 끝.
- 코드 펜스(``` · ~~~) 안의 `#` 줄은 헤딩이 아니다.
- YAML frontmatter(첫 줄 `---` 부터 다음 `---` 까지)도 헤딩을 찾는 대상이 아니다. 닫히지 않으면 frontmatter 가 아니다.
- 비밀처럼 보이는 헤딩 줄은 경로에 넣지 않는다.

## 한계

- 신선도는 (크기, mtime)으로 본다. 크기와 mtime 을 그대로 둔 수정은 말뭉치 수준에서 놓친다. 그 파일이 hit 로 나오면 hit 단위 sha256 확인이 잡는다.
- 걷는 동안 잰 (크기, mtime)을 기록한 뒤 파일을 읽는다. 그 사이에 바뀐 파일은 다음 질의가 낡았다고 보고 다시 만든다.
- 재색인은 전체 재색인이다. 바뀐 파일만 반영하는 오버레이는 3주 차 범위다.
- 말뭉치는 한 번에 하나다. 여러 말뭉치의 통계 합산은 3주 차 범위다.
- 색인 파일은 이 프로그램이 쓴 것만 믿는다(`hapax-core` README 의 "신뢰 범위").
