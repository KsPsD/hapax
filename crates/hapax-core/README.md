# hapax-core

hapax 검색 엔진의 핵심이다. 평문을 분석해 단일 파일 역색인으로 만들고, TAAT BM25 로 찾는다. tantivy 에 기대지 않는다.

| 모듈 | 내용 |
|---|---|
| `analysis` | 글 → 토큰 열(단어, 위치). `Arm::Ws`(tantivy `default` 와 같은 토큰 열), `Arm::M`(lindera ko-dic + Nori 기본값) |
| `vbyte` | u32 VByte 부호화 |
| `index` | 빌드(분석 → `HashMap` 누적 → 정렬 → `fst::Map` + VByte 포스팅·위치 → 파일 하나)와 읽기 |
| `search` | TAAT 전수 누적 BM25(k1·b 인자), 상위 k 힙 |
| `oracle` | 압축·사전 없이 토큰 열에서 바로 세어 모든 문서를 채점하는 대조용 구현 |

## 쓰기

```rust
use hapax_core::analysis::{Analyzer, Arm};
use hapax_core::index::{self, Index};
use hapax_core::search::{Bm25, Searcher};

let analyzer = Analyzer::new(Arm::M)?;
index::build(&analyzer, &[("d1", "형태소 분석기는 검색을 돕는다")], 4, "x.idx".as_ref())?;
let index = Index::open("x.idx".as_ref())?;          // 체크섬·구조 확인
let mut searcher = Searcher::new(&index, Bm25::new(0.9, 0.4)?);
let hits = searcher.search(&analyzer.terms("검색")?, 10)?;
```

MIRACL-ko 로 돌리는 명령은 [`hapax-bench`](../hapax-bench) 의 `core-index`·`core-search`·`core-oracle-check` 다.

## 분석

- **ws** 는 tantivy 0.27 `default`(`SimpleTokenizer` → `RemoveLongFilter::limit(40)` → `LowerCaser`)와 (단어, 위치) 열이 같다.
  - `char::is_alphanumeric` 이 아닌 글자에서 자른다.
  - 소문자로 바꾸기 **전** UTF-8 바이트 길이가 40 **미만**인 토큰만 남긴다. 버린 토큰도 위치 번호는 하나 차지한다.
  - 소문자는 ASCII 면 ASCII 규칙, 아니면 글자마다 `char::to_lowercase` 다(끝 시그마 특례 없음).
  - `hapax-bench` 테스트가 탐침 문장과 무작위 글 512개로 tantivy 와 대조한다.
- **M** 은 `Morph`(베이스라인에서 옮겨 왔다)가 낸 글을 ASCII 공백에서 자르고 같은 규칙으로 소문자로 바꾼다. 베이스라인의 tantivy 경로(`WhitespaceTokenizer` + `LowerCaser`)와 같은 열이다. 위치는 단어 순번이다.
- **분석 fingerprint**(sha256)는 개정 번호, 규칙 서술, M 의 의존성 판(Cargo.lock 의 lindera·유니코드 범주표), rustc 의 유니코드 판, 탐침 문장의 토큰 열을 해시한다. 색인 헤더에 들어가고 테스트로 고정돼 있다.

## 색인 파일

불변 파일 하나다. 임시 이름으로 쓰고 fsync 한 뒤 rename 한다. 같은 입력이면 같은 바이트가 나온다.

```text
헤더 208 B   magic · 체크섬(sha256, 이 칸만 빼고 파일 전체) · 형식 판 · arm · 분석 fingerprint
             · 말뭉치 fingerprint(입력 (id, 글) 열의 sha256) · N · 단어 수 · 총 토큰 수 · 구역 표
사전         fst::Map: 단어 → 포스팅 항목 오프셋
포스팅       단어마다: VByte df · VByte 문서 블록 길이 · 문서 블록 · 위치 블록
               문서 블록: VByte(docid 간격 << 1 | tf==1) [+ VByte tf]
               위치 블록: 문서마다 tf 개, 첫 위치 그대로·나머지 간격
문서 길이    N × u32(정확한 dl)
id 오프셋    (N + 1) × u32
id           외부 id 를 이어 붙인 것
```

- 채점은 문서 블록만 읽는다. 위치 블록은 문서 블록 길이로 건너뛴다.
- 열 때 체크섬·구역 경계·id 오프셋·Σ dl 을 확인한다. `Index::check_invariants` 는 전체를 디코딩해 docid 엄격 증가, 위치 엄격 증가, Σ tf = dl, df ≤ N, 항목들이 포스팅 구역을 빈틈없이 덮는지 본다.

## 점수

```text
score(d) = Σ_t c_t · ln(1 + (N − df + 0.5)/(df + 0.5)) · tf(k1+1) / (tf + k1(1 − b + b·dl/avgdl))
```

- dl 은 정확한 길이다(tantivy 처럼 1바이트로 양자화하지 않는다).
- `c_t` 는 분석한 질의에서 단어가 나온 횟수다. 베이스라인(단어마다 SHOULD 절, 중복이면 두 번 더함)과 같은 점수다.
- 동점은 docid(입력 순서) 오름차순이다.
- 점수는 f64 이고 연산 순서를 `Bm25::{idf, norm, term_score}` 로 고정했다. 문서 점수는 질의 단어가 처음 나온 순서로 더한다. oracle 이 같은 순서로 계산하므로 두 결과는 (docid, 점수 비트)까지 같다.
