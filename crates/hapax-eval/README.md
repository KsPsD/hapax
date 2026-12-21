# hapax-eval

검색 평가기다. TREC 형식 qrels 와 run 으로 지표를 내고, 두 시스템을 질의 단위로 짝지어 비교해 승격 여부를 판정한다.

## 사용

```sh
hapax-eval eval    --qrels qrels.tsv --run a.run --run b.run [--per-query q.tsv] [--json]
hapax-eval compare --qrels qrels.tsv --base a.run --run b.run [-m ndcg@10 -m recall@20] [--json]
hapax-eval agree   --qrels a.qrels --qrels b.qrels [--json]
hapax-eval disagree --judged judgments/a --judged judgments/b --out split.tsv
hapax-eval median  --judged judgments/a --judged judgments/b [--judged judgments/c] --out merged.qrels
hapax-eval paired  --a a.tsv --b b.tsv [--value-error 0] [--drop-top 5] [--json]
hapax-eval unjudged --qrels dev.qrels [--qrels more.qrels] --run a.run [--run b.run] --depth 10 --topics topics.tsv [--corpus <snapshot>] [--allow-missing-conditions] --out unjudged.tsv
```

| 명령 | 내는 것 |
|---|---|
| `eval` | run 마다 지표 평균. 기본 지표는 nDCG@10, Recall@20, Recall@100, MRR@10, Success@20, judged@10 이다. `--per-query` 를 주면 질의별 값을 TSV(run, qid, metric, value)로 남긴다 |
| `compare` | 기준 run 대비 Δ, paired bootstrap 95% CI, randomization test p, Holm 보정 p, σ_d, MDE, 승격 판정. 기본 지표는 승격 규칙의 두 지표(nDCG@10, Recall@20)다 |
| `agree` | 두 판정 집합(판정자 간 또는 같은 판정자의 재판정)의 일치도. 둘 다 판정한 (qid, docid) 쌍만 세고 일치율, Cohen κ(단순·선형 가중·이차 가중), 혼동표를 낸다 |
| `disagree` | 두 판정에서 등급이 다른 쌍을 `qid<TAB>docid` 줄(qid·docid 순)로 쓰고, 표준 출력에 쌍 수·갈린 쌍 수·비율을 낸다. 이 파일은 `hapax-bench pool --depth 0 --extra` 로 셋째 판정 묶음을 만드는 입력이다. 한쪽에만 있는 쌍이 있거나 쌍이 하나도 없으면 오류다 |
| `paired` | 단위(과제·질의)마다 값 하나씩인 두 표(`단위<탭>값`, 단위 집합이 같아야 한다)의 Δ(B − A), paired bootstrap 95% CI, sign-flip p, σ_d, MDE. qrels·run 에서 나오지 않는 지표(`hapax-bench ab-score` 의 `<지표>.<조건>.tsv`)에 쓴다. `--json` 에는 꼬리 민감도도 붙는다: 단위별 차이 d 의 중앙값(`median_diff`, 부호와 같은 폭으로 |중앙값| ≤ 2·`--value-error` 면 0), d < 0·> 0·동점(|d| ≤ 2·`--value-error`) 수(`negative`·`positive`·`zero`), |d| 상위 `--drop-top`(기본 5)개를 뺀 평균(`trimmed_mean`, 뺀 수 `dropped`·그 d 의 합 `dropped_sum`). 평균 Δ 가 몇 단위의 큰 차이로 움직였는지 본다. 사람이 읽는 한 줄은 그대로다 |
| `unjudged` | run 들의 상위 `--depth` 합집합에서 판정이 없는 쌍을 `qid<TAB>docid` 줄(qid·docid 순, 머리 줄 없음)로 쓴다. `disagree` 의 출력과 같은 꼴이라 `hapax-bench pool --depth 0 --extra` 로 판정 묶음을 만드는 입력이다. 표준 출력에는 JSON 한 덩어리를 낸다: 본 질의 수(`queries`), 합집합 쌍 수(`pairs`), 그 가운데 판정한 쌍(`judged`)·판정 없는 쌍(`unjudged`), 판정 없는 쌍이 있는 질의 수(`queries_with_unjudged`), run 마다 상위에 든 쌍(`top_pairs`)·판정 없는 쌍(`unjudged`)·그 run 만 올린 판정 없는 쌍(`unjudged_only`)·결과 없는 질의 수(`missing_queries`)·조건 파일의 `condition`(없으면 null), run 들의 사본(`corpus`, 조건 파일이 하나도 없으면 null)·`--corpus` 로 기대한 사본(`corpus_expected`)·모든 run 의 조건 파일을 대조했는지(`conditions_checked`), 입력 파일(qrels·run·질의 파일)의 sha256, `depth`. 규칙은 아래 [unjudged 의 규칙](#unjudged-의-규칙) |
| `median` | 두 판정 A·B 를 합친 qrels. A·B 가 같으면 그 등급, 다르면 셋째 판정 C 와 세 등급의 중앙값이다. A·B 의 쌍이 다르거나 하나도 없거나, 갈린 쌍이 C 에 없거나(C 를 주지 않은 경우 포함), C 에 A·B 에 없는 쌍이 있으면 오류다. C 에 A·B 가 같은 쌍이 있으면 쓰지 않고 그 수를 알린다. 합친 qrels 옆에 `<out>.meta.json`(입력 qrels 의 sha256, 판정 폴더의 조건·실제 모델, 같음·중앙값 쌍 수)을 쓴다 |

지표는 `-m` 으로 고른다(`ndcg@10`, `recall@20`, `mrr@10`, `success@20`, `judged@10` …). run 이름은 파일 이름에서 확장자를 뗀 것이다.

`disagree`·`median` 은 판정을 `--judged <hapax-bench judge 출력 폴더>` 로 받는다. 폴더의 `all.qrels` 와 `summary.json` 을 읽고, 합치기 전에 판정 조건을 견준다. 다르면 멈춘다(조건이 다른 판정을 조용히 섞지 않는다).

- 모든 폴더: 사본(snapshot)·기준 지문·플래그·CLI 판·환경(`env`)·발췌 규칙(`excerpt`).
- A·B: 같은 묶음이어야 한다. 묶음 `pool.json`·`pool.tsv` 의 sha256 과, 질의마다 판정자에게 준 글의 지문까지 같아야 한다.
- 검사 순서는 같은 판정자 → 덜 판정한 질의 → 같은 묶음 → 셋째다. 한쪽만 덜 판정했으면 묶음 검사보다 먼저 덜 판정했다고 멈춘다(처방은 묶음을 다시 만드는 것이 아니라 마저 판정하는 것이다). 그때 A·B(·C)의 조건·묶음 sha 도 다르면 "그 전에:" 로 함께 말한다(다른 풀의 폴더를 잘못 골랐으면 마저 판정해도 합칠 수 없다).
- A·B 는 서로 다른 판정자여야 한다. 실제 모델(`summary.json` 의 `models`, 비었으면 `model`)이 같거나 두 `all.qrels` 의 sha256 이 같으면 멈춘다. 같은 폴더를 두 번 주면 갈린 쌍 0 으로 통과해 판정자 하나의 판정에 이중 판정 기록이 붙기 때문이다. 같은 판정자의 재판정 일치도는 `agree` 로 잰다.
- 덜 판정한 질의(`summary.json` 의 `pending`)가 있는 폴더가 하나라도 있으면 멈춘다. A·B 가 같은 질의를 덜 판정했으면 쌍 집합이 같아 그 질의가 조용히 평가에서 빠지기 때문이다. 일부만 합칠 일이면 `--allow-pending` 을 준다. 그때도 폴더별 `pending` 수를 표준 출력에 쓰고, `median` 의 meta 에 `"allow_pending": true` 를 남긴다. `--allow-pending` 이어도 A·B 가 덜 판정한 질의가 서로 달라 쌍이 어긋나면 묶음 검사에서 멈추고, 폴더별 `pending` 수와 "마저 판정하라"를 함께 말한다.
- C(셋째): 갈린 쌍만 든 다른 묶음이라 묶음 지문은 보지 않는다. 대신 그 묶음 `pool.json` 의 `like`(`hapax-bench pool --like` 기록)가 A 의 묶음을 가리켜야 한다. C 의 실제 모델이 A 나 B 와 같아도 멈춘다(갈린 쌍의 중앙값이 그쪽으로 기운다).
- `summary.json` 에 이 칸들이 없는 옛 폴더(환경·발췌 규칙·묶음 칸이 생기기 전)는 멈춘다. 같은 판의 claude 로 `hapax-bench judge` 를 다시 돌리면 부를 질의가 없을 때 요약만 다시 쓴다. `all.qrels` 의 쌍 수가 `summary.json` 과 다르면 멈춘다.
- `--qrels` 로 파일만 주는 옛 쓰임도 된다. 그때는 조건을 견주지 않았다고 stderr 에 알리고, `median` 의 meta 에 `"checked": false` 를 남긴다. 두 파일이 바이트까지 같으면(sha256) 그때도 멈춘다(모델 칸은 없어 건너뛴다).

## unjudged 의 규칙

- **상위 N.** `eval` 이 지표 `@N` 에서 보는 문서와 같은 함수(`metrics::top_k`)로 고른다. rank 순서 그대로이고 같은 rank 는 파일 순서, score 로 다시 정렬하지 않는다. 그래서 "상위 10"이 nDCG@10 이 보는 10개와 같다. rank 가 겹치거나 score 가 같거나 어긋나는 질의는 `eval` 처럼 stderr 에 개수를 알린다.
- **판정.** 등급이 있으면(0·음수 포함) 판정한 쌍이다(`judged@k` 와 같다). `--qrels` 를 여러 번 주면 합집합이다.
  - 같은 쌍이 여러 파일에 같은 등급으로 있으면 하나로 본다. 등급이 다르면 두 파일 이름과 함께 멈춘다. 한 파일 안의 중복 규칙(같은 등급은 허용, 다른 등급은 오류)과 같다. 갈린 판정은 `median` 으로 먼저 합친다.
  - `hapax-bench ab-score --qrels` 는 같은 등급이어도 겹침 자체를 오류로 본다. 그쪽은 쌍마다 등급을 지표에 쓰므로 어느 판정 파일에서 왔는지가 하나로 정해져야 한다. 여기서는 판정했는지만 보므로 같은 등급은 합친다. 등급이 다르면 멈추므로 느슨하게 받아도 판정 여부가 틀리지 않는다.
- **질의.** `--topics` 는 꼭 준다. 꼴은 `hapax-bench pool --topics` 와 같다(`qid<TAB>질의`, 빈 줄·`#` 줄은 건너뛴다, qid 가 겹치면 오류). 그 파일의 질의만 보고, **질의 파일 밖 qid 가 섞인 run 은 멈춘다**(잠금 질의가 섞인 run 을 막는다). `pool --depth 0 --extra` 는 자기 `--topics` 에 없는 qid 만 거부하므로, 그 `--topics` 가 개발·잠금 질의를 다 담고 있으면 뒤에서 막아 주지 못한다.
  - 질의 파일이 UTF-8 BOM 으로 시작하면 "BOM" 이라고 알리고 멈춘다. `pool --topics` 는 BOM 을 벗기지 않으므로, 여기서만 벗기면 두 도구의 첫 qid 가 갈린다.
  - `#` 으로 시작하는 qid 가 run 에 있으면 멈춘다. `pool --extra` 가 그 줄을 주석으로 버린다.
  - 질의 파일의 질의가 어떤 run 에 없으면 멈추지 않고 그 run 의 `missing_queries` 로 세어 stderr 에 알린다(그 run 은 `eval` 에서도 그 질의가 0점이다).
- **run 출처.** run 마다 옆의 조건 파일 `<run>.cond.json`(`hapax-bench notes-core-search`·`notes-fuse`·`notes-search`·`core-search` 가 쓴다)을 `hapax-bench pool` 이 `--run` 에 하는 대조(`arms::pool_run_records`)와 같은 뜻으로 견준다. `pool --depth 0 --extra` 는 이 run 들을 보지 않으므로 여기서 견준다.
  - `topics_sha256` 이 문자열이면 `--topics` 바이트의 sha256 과 같아야 한다. RRF run 은 `components[].topics_sha256`(문자열인 것)마다도 견준다. 질의 글만 고친 질의 파일은 qid 가 같아 qid 검사로는 잡히지 않는다.
  - `run_sha256` 이 있으면 run 바이트의 sha256 과 같아야 한다(조건 파일을 쓴 뒤 run 이 바뀌지 않았다).
  - `condition.corpus` 는 있어야 하고 조건 파일이 있는 모든 run 에서 같아야 한다. `pool` 은 지금 사본과 견주지만 여기서는 사본을 모르므로 run 끼리 견주고, 그 값을 JSON `corpus` 에 싣는다.
  - RRF run 의 구성 run 과 같은 파일 이름이나 같은 조건의 run 을 같이 줬으면, 그 가운데 하나는 구성 run 의 sha256 과 같아야 한다.
  - 색인 헤더 checksum(`index_checksum`, `components[].index_checksum`)은 견주지 않는다. 팔마다 색인이 다른 것이 정상이고, 그 칸이 없는 옛 조건 파일(W5 전)과 섞여도 받는다.
  - 조건 파일이 없으면 멈춘다(`pool` 과 같다). run 을 복사하거나 이름을 바꿀 때 조건 파일이 따라오지 않으면 대조가 조용히 꺼지기 때문이다. 조건 파일이 원래 없는 run(MIRACL tantivy 기준선·`core-fuse`, W5 전 MIRACL `core-search`·옛 run)에만 `--allow-missing-conditions` 를 준다. 그때는 stderr 에 알리고 그 run 의 JSON `condition` 을 null 로 남긴다. JSON `conditions_checked` 는 모든 run 의 조건 파일을 대조했을 때만 true 다.
  - `--corpus <값>` 을 주면 조건 파일이 있는 모든 run 의 `condition.corpus` 가 `notes:<값>` 이어야 한다. 값은 판정 묶음의 `pool.json` `snapshot` 과 같은 값을 준다. `hapax-bench` 는 `pool.json` 의 `snapshot` 에 노트 사본 지문만 쓰고 조건 파일의 `condition.corpus` 에는 `notes:<지문>` 을 쓰므로, 여기서 `notes:` 를 붙인다(붙여서 주면 멈춘다). `--corpus` 없이는 run 끼리만 견주므로 모든 run 이 같은 옛 사본이면 통과한다. `--allow-missing-conditions` 로 넘어간 run 은 `--corpus` 로도 대조하지 못한다.
- **`--out`.** 입력(`--qrels`·`--run`·`--topics`·조건 파일)과 같은 파일이면(canonicalize) 멈추고 아무것도 지우지 않는다. 검사를 다 마친 뒤 임시 파일(`<out>.tmp-<pid>`)에 써서 `--out` 으로 옮긴다. 그 밖의 이유로 멈추면 옛 `--out` 을 지우고 지웠다고 stderr 에 알린다(옛 목록이 `pool --extra` 로 넘어가지 않게). 목록을 옮기는 것이 마지막 단계라(JSON 은 그 전에 글로 만든다) 지우는 파일은 늘 이 실행 전의 것이다. 옮긴 뒤 표준 출력 쓰기가 실패하면 목록을 그대로 두고 오류만 낸다. 인자 자체가 틀려 clap 이 멈출 때는 건드리지 않는다.
- **그 밖에 멈추는 경우.** `--depth 0`, 줄이 없는 run(그 팔의 쌍이 조용히 빠진다), 이름이 겹치는 run. 판정 없는 쌍이 0개인 것은 오류가 아니다(빈 파일을 쓴다).

## 입력 형식

- **qrels**: `qid iter docid grade`. 등급이 0보다 크면 정답이고, nDCG 의 이득(gain)은 등급을 그대로 쓴다.
- **run**: 정확히 여섯 필드 `qid Q0 docid rank score tag`.
- 파일 첫 줄의 UTF-8 BOM 은 벗긴다.
- 다음 경우는 오류로 멈춘다.
  - 한 질의 안에서 docid 가 겹칠 때
  - 같은 (질의, 문서) 판정의 등급이 서로 다를 때

## compare 의 통계

| 항목 | 방법 |
|---|---|
| 신뢰구간 | 질의별 차이의 paired bootstrap 95% CI(`--bootstrap`, 기본 1만 회) |
| 검정 | sign-flip randomization test. 질의 16개 이하면 전수, 넘으면 `--permutations` 개 표본으로 (극단 수+1)/(표본 수+1) |
| 다중 비교 | Holm 보정. 지표마다 run 묶음을 하나로 본다(묶음 크기는 `m` 열) |
| MDE | δ ≈ 2.80·σ_d/√n (양측 5%, 검정력 80%) |
| 판정 | nDCG@10 개선 CI 하한 > 0, Holm p < 0.05, Recall@20 개선 CI 하한 > −`--margin`(기본 0.02) |

- **공통 난수.** 모든 비교가 설정 시드(`--seed`) 하나에서 같은 bootstrap 재표집과 같은 부호 패턴을 쓴다.
  - 그래서 숫자는 질의별 차이와 설정에만 달려 있다. 인자 순서나 파일 이름을 바꿔도 같다.
  - bootstrap 횟수를 바꾸면 CI 는 달라져도 p 는 그대로다.
  - 난수열은 플랫폼과 무관하다. 다만 지표가 `log2` 를 거치므로 비트 단위 재현은 같은 플랫폼·툴체인에서만 보장한다.
- **반올림 동점.** randomization test 는 부동소수 반올림 폭 안의 차이를 동점으로 센다. 폭은 지표마다 오차 상한을 따로 두고 정한다.
- **경계에 있는 판정.** CI 하한이 0 근처이거나 p 가 α 근처면 시드를 바꿔 다시 돌리지 않는다. 대신 `--bootstrap`·`--permutations` 를 늘려 몬테카를로 오차를 줄인다. 시드를 바꿔 가며 고르는 것 자체가 다중 검정이다.
- **오류로 멈추는 경우**
  - 기준과 run 들의 이름이 겹칠 때
  - 다른 qrels 로 만든 평가끼리 비교할 때
  - 평가 질의가 0개일 때
  - 설정이 범위 밖일 때(`--margin` 은 [0, 1))
- 같은 지표를 두 번 주면 CLI 는 하나로 합친다. 라이브러리 `compare` 는 오류로 멈춘다.

## trec_eval 과 같은 점, 다른 점

- **순서.** rank 순서 그대로 평가하고, rank 가 같으면 파일 순서를 따른다.
  - trec_eval 은 점수로 다시 정렬하고 동점을 docid 역순으로 푼다.
  - 동점을 어떻게 푸는지도 시스템 출력의 일부라서 hapax 는 다시 정렬하지 않는다.
  - 다음 셋 중 하나에 해당하는 질의는 개수를 알린다.
    - rank 가 겹친다
    - rank 는 다른데 score 가 같다(trec_eval 이 docid 로 다시 정렬하는 곳)
    - rank 순서와 score 순서가 어긋난다
- **빠진 질의.** run 에 없는 질의는 모든 지표 0점으로 평균에 넣는다(trec_eval `-c` 와 같다).
- **정답 없는 질의.** 평가에서 빼고 개수를 알린다.
