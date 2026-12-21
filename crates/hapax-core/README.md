# hapax-core

hapax 검색 엔진의 핵심이다. 평문을 분석해 단일 파일 역색인으로 만들고, TAAT BM25(또는 BM25+·BM25F·BM25F+)로 찾는다. tantivy 에 기대지 않는다.

| 모듈 | 내용 |
|---|---|
| `analysis` | 글 → 토큰 열(단어, 위치). `Arm::Ws`(tantivy `default` 와 같은 토큰 열), `Arm::M`(lindera ko-dic + Nori 기본값), `Arm::G`(한글·한자 bigram, 가로 공백 접기), `Arm::MMixed`(M + 복합어 원형) |
| `vbyte` | u32 VByte 부호화 |
| `index` | 빌드(분석 → `HashMap` 누적 → 정렬 → `fst::Map` + VByte 포스팅·위치·블록 표 → 파일 하나, 형식 판 3), 이전 색인과의 병합 빌드, 읽기(판 1·2·3). 필드가 둘 이상인 layout 은 성긴 필드 블록·필드 길이를 더한다 |
| `search` | TAAT 전수 누적 채점(`Scorer`: BM25 는 k1·b, BM25+ 는 그에 δ, BM25F 는 k1·필드별 b·w(BM25F+ 는 δ)), 상위 k 힙 |
| `oracle` | 압축·사전 없이 토큰 열에서 바로 세어 모든 문서를 채점하는 대조용 구현 |
| `fusion` | RRF(팔별 상위 100, Σ 1/(60 + 순위)). 점수 동점을 유리수로 가려 docid 오름차순으로 자른다 |
| `fields` | 색인 글을 줄 단위로 필드(title·heading·body)에 나누는 규칙(layout `single`·`first-line`·`note`), 필드별 토큰 열, layout 지문. 마크다운 줄 판정(ATX·setext 헤딩, 코드 펜스, HTML 주석)을 CLI snippet 과 같이 쓴다 |
| `corpus` | 노트 말뭉치 설정(`CorpusConfig`)과 읽기 규칙: `.md` 걷기, 제외, BOM·제목 줄, 비밀처럼 보이는 줄 빼기, 경로 → docid. 벤치의 노트 평가와 `hapax` CLI 가 같이 쓴다 |

## 쓰기

```rust
use hapax_core::analysis::{Analyzer, Arm};
use hapax_core::index::{self, Index};
use hapax_core::search::{Bm25, Searcher};

let analyzer = Analyzer::new(Arm::M)?;
index::build(&analyzer, &[("d1", "형태소 분석기는 검색을 돕는다")], 4, "x.idx".as_ref())?;
let index = Index::open("x.idx".as_ref())?;          // 체크섬·구역 경계 확인(사전·포스팅은 check_invariants)
let mut searcher = Searcher::new(&index, Bm25::new(0.9, 0.4)?);
let hits = searcher.search(&analyzer.terms("검색")?, 10)?;
```

MIRACL-ko 로 돌리는 명령은 [`hapax-bench`](../hapax-bench) 의 `core-index`·`core-search`·`core-oracle-check` 다.

### 병합 빌드

바뀐 문서만 분석하고 나머지는 이전 색인에서 옮긴다. 최종 문서 열을 `Doc` 으로 준다.

```rust
use hapax_core::index::{Builder, Doc};

let previous = Index::open("x.idx".as_ref())?;
let mut builder = Builder::new(&analyzer, 4)?.with_base(&previous, corpus_fingerprint)?;
builder.add_docs(&[
    Doc::Base(0),                          // 이전 docid 0 을 그대로(엄격히 늘어나는 순서로만)
    Doc::New("d2", "새로 쓰거나 고친 글"),  // 분석한다
])?;                                       // 이전 docid 1 은 주지 않았으니 지워진다
builder.write("x.idx".as_ref())?;
```

- **결과는 같은 최종 열을 전체 빌드한 파일과 바이트가 같다**(I1). 말뭉치 fingerprint 는 바깥에서 준다(병합하는 쪽은 옮긴
  문서의 글을 모르므로 기본 정의 — 글의 sha256 — 를 계산할 수 없다). 전체 빌드도 `with_corpus_fingerprint` 로 같은 값을
  주면 된다. `tests/merge.rs` 가 무작위 편집 열(추가·수정·삭제, 단어가 생기고 사라지는 수정)과 경계(모두 삭제, 빈 이전
  색인, 모두 수정, 첫·마지막 문서, 위치가 많은 긴 문서)에서 스레드 1·3 으로 바이트를 견준다.
- 단어마다 사전 순서로 이전 사전을 흘려 읽으며 새 단어와 합친다. 이전 포스팅은 단어 하나씩만 디코딩한다. 새 포스팅이 없고
  빠진 문서도 없는 단어는 위치 블록을 통째로 옮기고 문서 블록만 새 docid 로 다시 부호화한다.
- 이전 색인이 깨졌는지는 통째로 옮긴 위치 블록의 값 개수 = Σ tf, 사전 오프셋의 순서, 문서마다 Σ tf = dl 로 본다. 어긋나면
  오류다(`check_invariants` 만큼 다 보지는 않는다 — 체크섬이 맞는 남의 파일을 믿지 않는 것은 같다).
- 이전 색인과 arm·분석 fingerprint 가 다르면 거부한다. layout·layout fingerprint 가 달라도 거부한다(`with_layout` 은 `with_base` 보다 먼저 부른다). 형식 판은 판 3 과 옛 판(single 은 판 1, 필드 색인은 판 2)을 받는다. 블록 표는 바탕에서 읽지 않고 최종 포스팅에서 다시 계산하므로, 바탕이 옛 판이거나 바탕의 B 가 달라도 결과는 판 3 전체 빌드와 바이트가 같다.
- 필드 색인에서도 결과는 전체 빌드와 바이트가 같다. 필드 블록은 단어마다 디코딩해 새 docid 로 다시 부호화하고, 위치 바이트는 그대로 옮기고, 필드 길이는 이전 표에서 옮긴다. 끝에 문서·필드마다 Σ tf_f = 필드 길이인지 본다. `tests/merge.rs` 가 layout 셋 모두, B 1·2·4·128, 옛 판 바탕으로 견준다.

## 분석

- **ws** 는 tantivy 0.27 `default`(`SimpleTokenizer` → `RemoveLongFilter::limit(40)` → `LowerCaser`)와 (단어, 위치) 열이 같다.
  - `char::is_alphanumeric` 이 아닌 글자에서 자른다.
  - 소문자로 바꾸기 **전** UTF-8 바이트 길이가 40 **미만**인 토큰만 남긴다. 버린 토큰도 위치 번호는 하나 차지한다.
  - 소문자는 ASCII 면 ASCII 규칙, 아니면 글자마다 `char::to_lowercase` 다(끝 시그마 특례 없음).
  - `hapax-bench` 테스트가 탐침 문장과 무작위 글 512개로 tantivy 와 대조한다.
- **M** 은 `Morph`(베이스라인에서 옮겨 왔다)가 낸 글을 ASCII 공백에서 자르고 같은 규칙으로 소문자로 바꾼다. 베이스라인의 tantivy 경로(`WhitespaceTokenizer` + `LowerCaser`)와 같은 열이다. 위치는 단어 순번이다.
  - 같은 것은 토큰 열까지다. tantivy 는 65,530 B(`MAX_TOKEN_LEN`)를 넘는 토큰을 색인과 fieldnorm(dl)에서 버리고, hapax M 은 버리지 않는다(ws 는 40 B 미만만 남기므로 해당 없다). MIRACL 에서는 영향이 없었다. 긴 미등록어(data URI·base64 등)가 나올 노트 말뭉치에서 다시 본다.
- **G**(W3 비교 팔)는 한글·한자 연속열을 겹치는 bigram 으로, 나머지는 ws 규칙으로 자른다. 사전이 없어 미등록어·붙여 쓴 말에 기대는 팔이다.
  - 한글: U+1100–11FF(자모), 3131–318C·318E(호환 자모, U+318D `ㆍ` 는 뺀다 — M 이 구두점으로 보는 글자다), A960–A97F·D7B0–D7FF(확장 자모), AC00–D7A3(음절), FFA0–FFDC(반각 자모). 한자: U+3400–4DBF, 4E00–9FFF, F900–FAFF, 20000–3FFFF. 두 범위 모두 `char::is_alphanumeric` 인 글자만이다.
  - 보이지 않는 글자:
    - 한글 채움 글자 U+115F·U+1160·U+3164·U+FFA0 은 한글에서 빼고 **가로 공백처럼** 다룬다. 공백 접기가 건너고, 토큰에 들어가지 않는다(`가\u{3164}나` → `가나`). 범주가 Lo 라 `char::is_alphanumeric` 은 통과하지만 소리 없는 자리 표시다.
    - 이체자 선택자(U+FE00–FE0F, U+E0100–E01EF)와 방점(U+302E·U+302F)은 **없는 글자로 본다**. 연속열을 끊지 않고 토큰에도 넣지 않는다(`漢\u{E0100}字` → `漢字`, `a\u{FE0F}b` → `ab`). 40 B 한도도 이 글자를 뺀 단어로 잰다.
  - 연속열 안 글자가 둘 이상이면 겹치는 bigram(`재무제표` → `재무` `무제` `제표`), 하나면 그 글자(unigram)다. 한글과 한자는 같은 연속열이다.
  - **공백 접기**: 연속열 사이에 가로 공백(`char::is_whitespace` 에서 LF·VT·FF·CR·NEL·U+2028·U+2029 를 뺀 것)만 있으면 하나의 연속열로 잇는다. `재무 제표` 와 `재무제표` 가 같은 bigram 을 낸다. 줄바꿈·구두점·라틴·숫자·그 밖의 글자는 경계다.
  - 라틴·숫자 등(한글·한자가 아닌 `char::is_alphanumeric`, `ㆍ`·채움 글자 제외)은 ws 와 같다: 영숫자 연속열, UTF-8 40 B 미만만 남기고(버린 토큰도 위치 하나), 같은 소문자 규칙. `가a나` 는 `가` `a` `나` 다.
  - 위치는 토큰 순번이다(bigram 하나가 위치 하나). NFC·전각/반각 접기는 하지 않는다(ws·M 과 같은 수준). `ｶﾅ`·`ＡＢ` 는 ws 처럼 그대로 단어다.
- **M-mixed**(W3 비교 팔)는 M 의 lindera 복합어 분해를 `Discard` 대신 `Mixed` 로 둔다: ko-dic 이 분해를 아는 복합어는 원형과 조각을 같이 낸다(`무궁화` → `무궁화` `무궁` `화`). 나머지는 M 과 같다.
  - 원형은 첫 조각과 같은 위치이고, 위치는 그 밖에는 M 처럼 단어 순번이다. 원형과 첫 조각이 같은 단어면 한 번만 둔다.
  - 품사로 거를 때 원형의 왼쪽 품사(`JKB+JX` 의 `JKB`)도 Nori 처럼 본다. lindera 의 품사 필터는 태그 전체(`JKB+JX`)를 비교해 `에선`·`했었` 같은 다형태소 원형을 남기기 때문이다. M 은 원형을 내지 않으므로 이 차이가 없다.
  - 문서 길이(dl)는 원형과 조각을 모두 센다(색인이 Σ tf = dl 을 요구한다). Lucene 의 `discountOverlaps` 처럼 겹친 토큰을 빼지 않는다.
  - **한계**: 원형은 사전이 분해를 아는 복합어에만 생긴다. 사전에 없는 말(미등록어)은 M 과 똑같이 미등록어 처리만 받고 원형을 따로 남기지 않는다. 그런 말은 G 가 맡는다.
- **분석 fingerprint**(sha256)는 개정 번호, 규칙 서술, M·M-mixed 의 의존성 판(Cargo.lock 의 lindera·유니코드 범주표), rustc 의 유니코드 판, 탐침 문장의 토큰 열을 해시한다. G·M-mixed 는 위 규칙을 건드리는 탐침 문장 5개를, G 는 보이지 않는 글자 탐침 2개를 더 해시한다(ws·M 의 값은 그대로다). 색인 헤더에 들어가고 테스트로 고정돼 있다.

## 필드

`fields` 는 색인 글을 줄 단위로 필드에 나눈다. 필드는 **색인 글의 줄을 나눈 것**이라 글을 더하거나 빼지 않는다. 그래서 토큰 열·dl·문서 단위 df 가 한 필드 색인과 같고, 필드를 나눠 바뀌는 것은 tf 정규화뿐이다. 필드 색인([색인 파일](#색인-파일))과 BM25F([점수](#점수))가 이 규칙을 쓴다.

- **줄**: 색인 글(노트는 `Filter::note_text` 가 만든 `파일 이름\n본문`, BOM·비밀 줄 처리 뒤, MIRACL 은 `title\ntext`)을 `\n` 에서 나눈다. 줄 판정은 `\n` 바로 앞의 `\r` 하나를 뗀 글에 건다(CLI snippet 과 같다). 분석은 `\n` 사이의 글 그대로에 건다.
- **layout**: 필드 번호는 아래 순서이고 본문이 늘 마지막이다.

  | layout | 필드(번호 순) | 규칙 |
  |---|---|---|
  | `single` | body | 모든 줄 |
  | `first-line` | title, body | 0번 줄이 title |
  | `note` | title, heading, body | 아래 |

- **`note`**
  - 0번 줄(파일 이름)은 늘 `title` 이다.
  - front matter: 1번 줄이 `---` 이고 그 뒤에 `---` 줄이 또 있으면 그 사이(경계 줄 포함)다. `body` 다. 닫히지 않으면 front matter 가 아니다.
  - 첫 H1(front matter 뒤, 코드 펜스·HTML 주석 밖에서 처음 나오는 ATX 1단계 헤딩 한 줄)은 `title` 이다.
    글 없는 `#` 줄도 ATX 1단계 헤딩이라 첫 H1 자리를 차지한다. 그러면 그 뒤의 글 있는 H1 은 `heading` 이다(정의를 글자대로 따른다).
  - 나머지 헤딩 줄(ATX 1–6단계, setext 의 글 줄과 밑줄 줄)은 `heading` 이다. setext 1단계도 `heading` 이다. 펜스·주석·front matter 안은 헤딩이 아니다.
  - 그 밖의 줄은 `body` 다. 별칭·태그·front matter 의 `title`·코드 블록도 `body` 다.
  - 겹침은 따로 다루지 않는다. 첫 H1 이 파일 이름과 같아도 둘 다 `title` 이다.
  - 헤딩·펜스·주석 판정은 CLI snippet 의 헤딩 경로와 같은 함수, 같은 순서다. ATX 는 들여쓰기 3칸까지, `#` 뒤에 공백·탭이나 줄 끝이 있어야 한다(`#태그` 는 헤딩이 아니다). setext 글 줄은 블록 뒤(빈 줄·헤딩·펜스·주석 뒤)의 한 줄 문단이다.
  - 노트의 색인 글은 비밀처럼 보이는 줄을 뺀 뒤의 글이고, snippet 헤딩 경로는 원문을 본다. 그래서 두 배정이 갈릴 수 있다. 뺀 줄의 앞뒤 줄은 setext·블록 판정이 달라질 수 있다(예: 문단 줄과 밑줄 사이의 줄을 빼면 둘이 붙어 setext 가 된다). 뺀 줄이 펜스·주석을 여닫는 줄이었으면 그 뒤 배정이 통째로 갈린다(결정 028 의 알려진 한계).
- **토큰 열**: 필드의 토큰 열은 그 필드에 속한 줄마다 분석해 이은 것이다(`Layout::tokens`). 위치는 문서 전체 순번이다. 줄의 위치는 앞 줄들이 차지한 위치 칸 수(`Analyzer::tokens_into`)만큼 민다. ws·G 는 버린 긴 토큰도 칸을 차지하므로 칸 수는 마지막 토큰 위치 + 1 보다 클 수 있다. 필드 길이는 그 필드의 토큰 수다(M-mixed 원형도 센다 — dl 과 같은 셈법).
- **I-9**(줄 닫힘): 줄마다 분석해 이은 열 = 글 전체를 한 번에 분석한 열(단어·위치). ws·G 는 줄바꿈이 늘 경계라 정의로 성립한다. M·M-mixed(lindera)는 잰 사실이다. `tests/fields.rs` 의 proptest(분석기 넷)와 `hapax-bench` 의 `notes-field-stats`·`field-stats`(말뭉치 대조)가 지킨다. 이 성질이 어느 문서에서 깨지면 "줄마다 분석해 이은 것"을 정본으로 둔다. 필드 색인은 문서마다 `Layout::tokens` 로 한 번만 분석하고, 문서 블록·위치 블록의 전체 토큰 열은 필드 열을 위치로 합쳐 만든다(`FieldTokens::merged`·`into_merged`, 위치가 같으면 필드 번호가 작은 쪽). 그래서 single 색인과 같은 바이트(I-3)·같은 BM25(I-4)는 I-9 가 성립할 때의 성질이다.
- **판과 지문**: 규칙의 판은 `FIELD_RULES_REVISION`(지금 1)이다. layout 지문(`Layout::fingerprint`)은 규칙 이름·판·필드 이름·고정 탐침 글의 줄 → 필드 배정을 sha256 으로 해시한다(분석 지문과 같은 방식). 지문은 시험(`fingerprints_are_pinned`)으로 고정돼 있다. 탐침이 지나는 갈래·경계의 변경은 지문을 바꾼다(갈래를 끄거나 경계값을 한 칸 옮기는 변이 51가지로 확인). 탐침에 없는 갈래·경계의 변경은 시험이 잡지 못한다. 그래서 줄 판정 함수(CLI snippet 과 같이 쓴다)를 고칠 때는 그 갈래·경계가 탐침에 있는지 먼저 보고, 없으면 탐침을 보탠다. 배정이 바뀌면 판을 올린다.

## 합치기(RRF)

`fusion::fuse(runs, k, depth)` 는 run 마다 상위 `depth` 개만 보고 문서 점수를 Σ 1/(k + 순위)(순위는 1부터)로 낸다. 기본은 k 60, depth 100 이다. 질의 때 합친다(합친 색인을 따로 두지 않는다).

- 동점은 docid 오름차순이다. f64 합은 순서에 따라 끝자리가 달라 원리상 같은 점수(1/66 + 1/99 = 1/72 + 1/88)를 갈라 놓을 수 있다. 그래서 순서는 분자·분모를 u128 로 둔 유리수로 정한다. run 에 적는 f64 점수는 그 유리수를 바르게 반올림한 값이라(가장 가까운 f64), 점수가 순서와 어긋나지 않고 정확히 같은 점수는 비트까지 같다. run 8개(depth 100, k 60)까지 u128 에 들어가고, 넘으면 오류다.
- 한 run 의 상위 `depth` 안에 같은 문서가 두 번 나오면 오류다.

## 색인 파일

불변 파일 하나다. 임시 이름으로 쓰고 fsync 한 뒤 rename 한다. 같은 입력이면 같은 바이트가 나온다. 지금 코드는 **판 3** 만
쓰고(필드 수와 상관없이), 판 1·2·3 을 모두 읽는다. 세 판 모두 검색 결과가 (docid, 점수 비트)까지 같다.

```text
헤더 256 B   magic · 체크섬(sha256, 이 칸만 빼고 파일 전체) · 형식 판(3) · arm(0 ws, 1 m, 2 g, 3 m-mixed)
             · F(필드 수, 1..=4) · layout 코드(0 single, 1 first-line, 2 note) · log2 B(블록 표의 블록 크기, 0..=16)
             · 분석 fingerprint · 말뭉치 fingerprint(기본은 입력 (id, 글) 열의 sha256, 바깥 값을 줄 수 있다) · N · 단어 수
             · 총 토큰 수 · layout fingerprint(F = 1 이면 0) · 구역 표 6칸
사전         fst::Map: 단어 → 포스팅 항목 오프셋
포스팅       단어마다: VByte df · [df > B] VByte 블록 표 길이 · 블록 표
                       · VByte 문서 블록 길이 · [F ≥ 2] VByte 필드 블록 길이 · 문서 블록 · [F ≥ 2] 필드 블록 · 위치 블록
               블록 표: VByte 단어 max tf · VByte 단어 min dl
                        · 블록마다 VByte(마지막 docid 간격) · VByte 블록 바이트 수 · VByte 블록 max tf · VByte 블록 min dl
               문서 블록: VByte(docid 간격 << 1 | tf==1) [+ VByte tf]
               필드 블록: 본문 밖 필드에 단어가 있는 문서만, docid 오름차순
                 F = 2: VByte(간격 << 1 | tf_0==1) [+ VByte tf_0]   (본문 밖 필드가 하나라 있음 비트가 늘 1 → tf 1 표지로 쓴다)
                 F ≥ 3: VByte(간격 << (F−1) | mask) · 있는 필드마다 VByte tf_f
               본문 tf = 문서 블록의 tf − Σ 본문 밖 tf_f
               위치 블록: 문서마다 tf 개, 첫 위치 그대로·나머지 간격
문서 길이    N × u32(정확한 dl)
필드 길이    (F−1) × N × u32, 필드 번호 순(본문 길이 = dl − Σ). F = 1 이면 길이 0
id 오프셋    (N + 1) × u32
id           외부 id 를 이어 붙인 것
```

- **블록 표**(판 3): 문서 블록을 포스팅 B 개씩(마지막은 나머지) 나눈 블록마다 마지막 docid·바이트 수·max tf·min dl. dl 은
  BM25 가 `Bm25::norm` 에 넣는 길이(문서 길이 구역)다(`Searcher::new`·`try_new` 처럼 길이 함수가 항등일 때. `Searcher::with_lengths` 는 바꾼 길이를 넣으므로 이 하한이 그 검색기에는 맞지 않을 수 있다). 표는 매개변수(k1, b, w)와 무관한 재료라 점수 상한은 질의 때 세운다.
  블록 j 는 블록 j−1 의 마지막 docid 에서 시작해 디코드한다(`TermPostings::blocks`·`block_docs`). df ≤ B 면 표가 없다. B 는
  `Builder::with_block_log2`(기본 log2 B = 7, B 128)로 정하고 헤더에 적힌다. 판을 올리지 않고 바꿀 수 있다. 표는 최종 문서
  블록과 최종 문서 길이에서 계산해(전체 빌드와 병합이 같은 함수) 병합 = 전체 빌드가 바이트로 성립한다.
- 판 3 은 판 1·2 의 문서·필드·위치 부호화를 그대로 두고 블록 표와 헤더 칸을 더했다. 그래서 판 1(single)·판 2(필드 색인)
  색인을 열어 검색하고 병합의 바탕으로 쓸 수 있다(결과는 판 3). `Index::to_legacy_bytes` 는 판 3 을 같은 내용의 판 1·2
  바이트로 내린다. `tests/format_v3.rs` 가 바뀌기 전 코드가 쓴 판 1·2 고정 픽스처로 이것과 단어별 블록 바이트·검색 결과를
  확인한다.
- 결과 문서(W1–W4)에 적힌 색인 체크섬은 그때 만든 판 1·2 색인의 값이다. 판 3 코드로 다시 만들면 체크섬은 다르다.
  검색 결과(run)는 바이트까지 같다. MIRACL 네 분석기(dev·train, (0.9, 0.4))와 M-mixed first-line BM25F 에서 판 1·2 색인
  run 과 판 3 색인 run 의 sha256 이 같은 것을 확인했다.
- **판 1**(옛 single): 헤더 208 B, 45..48 예약(0), 구역 표 5칸(필드 길이 없음), 항목에 블록 표가 없다.
  **판 2**(옛 필드 색인): 헤더 256 B, F 2..=4, 47 예약(0), 항목에 블록 표가 없다.
- 열 때 헤더를 본다: layout 코드·F 범위, F 가 layout 의 필드 수와 같은지, F = 1 이면 코드·layout fingerprint 0 과 필드 길이
  구역 길이 0, log2 B ≤ 16. 필드 길이 구역의 크기와 문서마다 Σ 본문 밖 len_f ≤ dl 도 본다. `check_invariants` 는 필드
  블록의 docid ⊂ 문서 블록의 docid·엄격 증가·mask ≠ 0·Σ 본문 밖 tf_f ≤ tf, 문서·필드마다 Σ_t tf_f = len_f 를 보고(I-1·I-2),
  블록 표가 있으면 블록마다 디코드해 마지막 docid·포스팅 수·(max tf, min dl)이 표와 같은지, 블록 바이트 수의 합 = 문서 블록
  길이, 단어 max tf·min dl 이 블록 값의 최대·최소인지 본다.
- BM25·BM25+ 는 필드 블록을 건너뛰어 single 색인과 같은 점수다(I-4). 한계: N < 2^(33−F).
- 바이트는 `tests/index.rs` 의 `index_bytes_are_pinned`(single)·`tests/arms.rs` 의 같은 이름(G·M-mixed)·
  `tests/fields_index.rs` 의 `field_index_bytes_are_pinned`(고정 말뭉치 × layout 둘 × 분석기 둘)가 고정한다. 각 시험은 판 1·2 로
  내린 바이트의 값(판 3 전 값)도 묶는다. 부호화를 바꾸면 `FORMAT_VERSION` 을 올린다.

- G·M-mixed 는 arm 번호만 더했고 형식 판은 그대로다. 그 전 바이너리는 번호를 몰라 이 색인을 열지 않는다(`Arm::from_code` 가 거부한다). ws·M 색인 바이트는 바뀌지 않았다.
- BM25·BM25+ 는 문서 블록만 읽고, BM25F 는 문서 블록과 필드 블록(F ≥ 2)을 읽는다. 위치 블록은 길이로 건너뛴다. 블록 표는 전수 검색이 건너뛰고, 가지치기 검색(`Strategy::MaxScore`·`Auto`)이 단어 상한과 찾아가기에 쓴다(아래 "가지치기").
- 열 때(`Index::open`) 확인하는 것은 체크섬·헤더, 구역 경계, 문서 길이·id 오프셋 구역의 크기, id 오프셋, Σ dl 이다. 사전(fst)과 포스팅은 열 때 보지 않는다. `Index::check_invariants` 가 전체를 디코딩해 docid 엄격 증가, tf ≥ 1, 위치 엄격 증가, Σ tf = dl, df ≤ N, 항목들이 포스팅 구역을 빈틈없이 덮는지, 위의 블록 표 검사를 본다.
- **신뢰 범위**: 체크섬은 우발 손상(잘린 쓰기, 디스크 오류)을 잡는 용도다. 인증이 아니라서, 바이트를 바꾸고 체크섬을 다시 계산한 파일은 열린다. **남이 준 색인 파일은 신뢰하지 않는다.** 그런 파일은 검색 중에 fst 안에서 panic 할 수 있다(fst 0.4 `Fst::new` 는 구조를 다 검증하지 않는다). 포스팅이 깨졌으면 검색이 오류를 내거나 틀린 결과를 낸다. 필드 길이를 바꾼 파일은 BM25F 몫이 유한하지 않을 수 있는데(필드 길이 0 인데 그 필드에 단어가 있고 b_f = 1 이면 NaN), BM25F 검색은 그런 몫을 오류로 바꾼다. `check_invariants` 는 이 위조를 Σ_t tf_f ≠ len_f 로 잡는다. 가지치기 검색은 블록 표를 믿고 쓴다(열 때 검사하지 않는다). 그래서 체크섬을 다시 맞춘 위조 블록 표(max tf 를 줄이거나 min dl·last 를 바꾼 표)에서는 가지치기 결과가 조용히 틀릴 수 있다(전수 검색은 블록 표를 읽지 않아 영향이 없다). 우발 손상은 체크섬이 잡고, 위조는 `check_invariants` 가 블록마다 디코드해 잡는다.

## 가지치기

`Searcher::with_strategy(Strategy::MaxScore)`(또는 `Strategy::Auto { min_postings }`)를 고르면 BM25·BM25+ 를 DAAT MaxScore(Turtle & Flood 1995)로 가지친다. 결과는 전수와 (docid, 순위, 점수 비트)까지 같다. 기본은 `Strategy::Exhaustive`(전수 TAAT)다. CLI·MCP 는 기본값을 쓴다.

```rust
use hapax_core::search::{Bm25, Searcher, Strategy};

let mut searcher = Searcher::new(&index, Bm25::new(0.9, 0.4)?).with_strategy(Strategy::MaxScore);
let hits = searcher.search(&terms, 10)?;            // 전수와 같은 hit
let route = searcher.last_stats().route;            // Route::MaxScore 또는 Route::Exhaustive(까닭)
```

- **단어 상한**: df > B 면 블록 표의 단어 (max tf, min dl) 꼭짓점, df ≤ B 면 목록을 다 풀어 낸 실제 최댓값(푼 목록이 커서 버퍼다). 상한은 `Searcher::bounds()` 로만 얻는다(`search::bounds`).
- **알고리즘**: 단어를 상한 오름차순으로 놓고 앞쪽 누적이 θ(힙이 k 개 찬 뒤의 최저 점수) 이하인 단어를 비필수로 돌린다. 후보는 필수 목록의 최소 docid 다. 비필수는 상한 큰 것부터 블록 표로 찾아가고(last ≥ 목표인 블록만 디코드), 찾아가기 전마다 `upper(알려진 몫 + 남은 상한) ≤ θ` 면 후보를 버린다.
- **비트가 같은 까닭**: 최종 점수는 질의 순서 칸을 0.0 부터 더한 값 하나다(TAAT 와 같은 함수·입력·순서). 비교에는 여유 `1 + 2⁻⁴⁰` 을 건 상한만 쓴다. 그 상한이 f64 최종 점수 이상이라는 것은 `proofs/Hapax/Float.lean` 의 `score_le_upper_f64` 가, `≤ θ` 로 잘라도 top-k 가 같다는 것은 `proofs/Hapax/Ranking.lean` 의 `prune_daat` 가 준다. 정리의 가정을 지키는 자리는 `search::prune` 모듈 문서에 있다.
- **전수로 가는 경우**(전략과 상관없이, `Fallback`): 판 1·2 색인(블록 표 없음), `with_lengths` 검색기, BM25F·BM25F+, 묶은 질의 단어 > 1,024(`MAX_PRUNE_TERMS`). `Strategy::Auto` 는 Σdf < T 도 전수다(T 는 지연 측정으로 고른다).
- **기능**: `counters` 는 장비와 무관한 셈(디코드한 포스팅, 계산한 몫, 끝까지 채점한 문서, 찾아가기, 읽은 블록 표 항목)을 `last_stats().counts` 에 센다. 끄면 셈 코드가 없다. `bound-audit` 은 질의마다 전수 점수를 따로 내어 상한 위반(실제 점수 > 판정한 상한)과 비트 불일치를 `last_stats().audit` 에 센다(시험·정확성 행렬 전용).
- 시험: `tests/prune.rs`(I-10 가지치기 = 전수, I-11 위반 0 은 `--features bound-audit`, 디스패치).

## 점수

```text
BM25    score(d) = Σ_t c_t · idf(t) · q(t, d)
BM25+   score(d) = Σ_t c_t · idf(t) · (q(t, d) + δ)        δ ≥ 0, t 가 있는 문서에서만 더한다
q(t, d) = tf(k1+1) / (tf + k1(1 − b + b·dl/avgdl))
idf(t)  = ln(1 + (N − df + 0.5)/(df + 0.5))
```

채점 종류는 `Scorer` 로 고른다. `Searcher::new`·`Oracle::search` 는 `Scorer` 나 `Bm25`·`Bm25Plus`·`Bm25F` 를 받는다. `Scorer::bm25()` 는 BM25 계열에서만 `Some` 이다(BM25F 는 `Scorer::fields()`).

```rust
use hapax_core::search::{Bm25, Bm25Plus, Searcher};

let bm25 = Bm25::new(0.9, 0.4)?;
let mut plus = Searcher::new(&index, Bm25Plus::new(bm25, 1.0)?);  // BM25+, δ 1
```

- dl 은 정확한 길이다(tantivy 처럼 1바이트로 양자화하지 않는다). 파일에도 정확한 길이를 저장하므로, 채점 때 양자화하려면 `Searcher::with_lengths` 로 길이 함수를 바꾸면 된다.
- `c_t` 는 분석한 질의에서 단어가 나온 횟수다. 베이스라인(단어마다 SHOULD 절, 중복이면 두 번 더함)과 같은 점수다.
- 동점은 docid(입력 순서) 오름차순이다.
- 점수는 f64 이고 연산 순서를 `Bm25::{idf, norm, term_score}`·`Bm25Plus::term_score` 로 고정했다. 문서 점수는 질의 단어가 처음 나온 순서로 더한다. oracle 이 같은 `Scorer`·같은 순서로 계산하므로 두 결과는 (docid, 점수 비트)까지 같다.
- **BM25+**(Lv·Zhai 2011)는 단어가 있는 문서마다 `c_t · idf · δ` 를 포화 **밖**에 더한다. 그래서 문서가 아무리 길어도 단어 하나가 있는 문서와 없는 문서의 점수 차가 그 아래로 내려가지 않는다(LB2 하한). BM25 는 (k1, b) 에 따라 긴 문서에서 이 하한을 어긴다.
  - δ 는 유한한 0 이상, 상한 `Bm25Plus::MAX_DELTA`(1e6)다. 음수·NaN·inf 는 `Bm25Plus::new` 가 거부한다. −0 은 +0 으로 둔다.
  - 몫은 `weight · (q + δ)` 다. `q` 는 BM25 몫의 괄호 안과 같은 식·같은 연산 순서라, δ = 0 이면 `q + 0.0 = q` 로 BM25 와 점수 비트가 같다(`tests/scorer.rs`).
  - 단어가 있는 문서의 몫은 0 보다 크다. 수학적으로는 k1 > 0 이면 `c_t·idf·(k1+1+δ)` 보다 작다(k1 = 0 이면 q = 1 이라 같다). f64 에서는 norm 이 tf 에 비해 아주 작으면(`tf + norm` 이 tf 로 반올림, 예: k1 1e-20) 상한과 같거나 끝자리 하나만큼 넘을 수 있다. 엄격한 `<` 를 보는 시험은 k1 ≥ 0.1 범위다. tf 가 늘면 줄지 않는다.
  - 몫이 늘 양수라서 누적기의 "처음 닿은 문서" 판정(누적값이 0.0)이 그대로 성립한다. 맞은 문서 집합은 BM25 와 같다.
  - 색인 형식은 그대로다. BM25+ 는 BM25 와 같은 문서 블록·문서 길이만 읽는다.

```text
BM25F   score(d) = Σ_t c_t · idf(t) · (x(k1+1)/(x + k1) + δ)      BM25F 는 δ = 0, BM25F+ 는 δ ≥ 0
x(t, d) = Σ_{f : tf_f > 0} w_f · tf_f / B_f(d),  B_f(d) = (1 − b_f) + b_f · len_f(d) / avglen_f
```

- `Bm25F::new(layout, k1, b, w)` 는 필드 번호 순 `b`·`w` 를 필드 수만큼 받는다. 0 ≤ k1 ≤ 1e6, 0 ≤ b_f ≤ 1, 1e-6 ≤ w_f ≤ 1e6(유한)이다. w_f = 0·NaN·inf 는 거부한다(0 이면 단어가 있어도 몫이 0 이 될 수 있어 누적기의 처음 닿음 판정이 깨진다. 하한 1e-6 은 아주 작은 w 에서 x 가 0 으로 내려가지 않게 둔다). `with_delta(δ)` 가 BM25F+ 다.
- idf 는 문서 단위 df(BM25 와 같은 `Bm25::weight`)다. avglen_f = Σ len_f / N(빈 필드도 N 에 든다).
- 연산 순서: 문서마다 `Bm25F::inv` 로 `inv_f[d] = w_f / ((1.0 − b_f) + b_f · (len_f as f64 / avglen_f))` 를 미리 계산하고, `Bm25F::term_score` 가 필드 번호 오름차순으로 `tf_f as f64 * inv_f[d]` 를 더해(tf_f = 0 인 필드는 더하지 않는다 — b_f = 1, len_f = 0 이면 inv 가 inf 다) `q = (x * (k1 + 1.0)) / (x + k1)`, 몫 = `weight * (q + δ)` 를 낸다. 엔진과 oracle 이 이 두 함수를 부른다. δ = 0 이면 BM25F 와 비트가 같다(I-7).
- 필드 색인이 있어야 한다(`Searcher::try_new`·`try_with_lengths` 는 layout 이 다르면 오류, `new`·`with_lengths` 는 panic). single 색인은 `single` BM25F(필드 하나)를 받는다.
- 이름 조각(`Scorer::label`): `bm25f_<layout>-k1_<k1>-b_<b…>-w_<w…>[-delta_<δ>]`. BM25·BM25+ 의 조각은 그 전과 같다.
