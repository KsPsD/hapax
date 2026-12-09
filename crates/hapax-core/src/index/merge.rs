//! 병합 쓰기: 이전 색인의 사전을 단어 순서로 훑으며 새로 분석한 문서의 단어와 합친다.
//!
//! 단어마다 다음을 한다(이전 사전과 새 단어 목록은 둘 다 바이트 사전순이라 두 갈래 병합이다).
//!
//! 1. 이전 포스팅을 docid 순서로 읽으며 최종 열에 없는 문서를 빼고 docid 를 새 순번으로 바꾼다. 이전 문서는 docid 가
//!    늘어나는 순서로만 이으므로([`super::Builder::add_docs`]) 바꾼 순번도 늘어난다.
//! 2. 새 문서의 포스팅(이미 새 docid)과 docid 순서로 합친다. 두 쪽의 docid 는 겹치지 않는다.
//! 3. 문서 블록은 전체 빌드와 같은 규칙(`간격 << 1 | tf==1`, tf ≠ 1 이면 tf)으로 다시 부호화한다. 위치 바이트는
//!    문서마다 그대로 옮긴다(위치 간격은 문서 안에서만 이어지므로 docid 와 무관하다).
//! 4. 합친 df 가 0 이면 그 단어를 사전에서 뺀다. 이전에 없던 새 단어는 사전 순서 자리에 들어간다.
//!
//! 그래서 같은 최종 열을 전체 빌드한 파일과 바이트가 같다. 이전 색인은 단어 하나씩만 디코딩한다(전체를 풀어 올리지
//! 않는다). 새 포스팅 구역은 메모리에 모은다(헤더의 구역 표와 사전이 포스팅보다 앞에 있어서다).
//!
//! **통째로 옮기는 길**: 새 포스팅이 없고 최종 열에서 빠진 문서도 없는 단어는 위치 블록을 한 번에 옮기고 문서 블록만
//! 다시 부호화한다([`carry`]). 위치 블록의 끝은 이전 사전의 다음 항목 오프셋이다. 파일 하나를 고치면 대부분의
//! 단어가 이 길로 간다. 문서마다 위치 값을 세어 건너뛰는 일은 그 파일의 옛 글에 든 단어에만 한다.
//!
//! 이전 색인이 깨졌는지는 셋으로 본다. 통째로 옮긴 위치 블록이 정확히 Σ tf 개의 값인지, 이전 사전의 항목 오프셋이
//! 순서대로인지, 끝에 문서마다 Σ tf = dl 인지다. 어긋나면 오류다(CLI 는 전체 재색인으로 넘어간다).
//!
//! **문서 블록·위치의 부호화를 바꾸면 [`super::FORMAT_VERSION`] 을 올린다.** 병합은 이전 색인의 위치 바이트를
//! 디코딩하지 않고 그대로 옮기고, 문서 블록도 이전 색인이 이 판의 규칙으로 쓰였다고 보고 읽는다. 판을 그대로 두고
//! 부호화만 바꾸면 이전 판이 쓴 색인과 병합한 결과에 옛 부호화가 섞인다. 체크섬은 새로 계산하므로 맞고, 값 개수가
//! 맞으면 위 검사도 통과할 수 있다. 판을 올리면 이전 색인을 열지 못해(`Header::parse`) CLI 가 전체 재색인한다.
//! 부호화가 바뀌었는지는 `tests/index.rs` 의 `index_bytes_are_pinned`(작은 고정 말뭉치의 색인 sha256, 두 arm)가 잡는다.

use std::cmp::Ordering;

use anyhow::{Context, Result, anyhow, ensure};
use fst::Streamer;

use super::{Base, DROPPED, Dictionary, DocReader, PostingBytes, TermAcc, TermPostings};
use crate::vbyte;

/// 단어 하나의 포스팅을 docid 순서로 내는 읽개.
struct Cursor<'b> {
    docs: DocReader<'b>,
    /// 위치 블록부터(끝은 문서마다 tf 개를 세어 안다)
    positions: &'b [u8],
    pos: usize,
    /// 이전 색인이면 이전 → 새 docid(최종 열에 없으면 [`DROPPED`]). 새 문서면 `None`(이미 새 docid 다).
    remap: Option<&'b [u32]>,
}

/// 합칠 포스팅 하나: (새 docid, tf, 그 문서의 위치 바이트).
type Posting<'b> = (u32, u32, &'b [u8]);

impl<'b> Cursor<'b> {
    fn base(postings: TermPostings<'b>, remap: &'b [u32]) -> Self {
        Self {
            docs: postings.docs(),
            positions: postings.tail,
            pos: 0,
            remap: Some(remap),
        }
    }

    fn new(acc: &'b TermAcc) -> Self {
        Self {
            docs: DocReader {
                bytes: &acc.docs,
                pos: 0,
                doc: 0,
                first: true,
            },
            positions: &acc.positions,
            pos: 0,
            remap: None,
        }
    }

    /// 다음 포스팅. 최종 열에 없는 이전 문서는 위치 바이트만 건너뛰고 넘긴다.
    fn next(&mut self) -> Result<Option<Posting<'b>>> {
        loop {
            let Some((doc, tf)) = self.docs.next_doc()? else {
                return Ok(None);
            };
            let start = self.pos;
            self.pos = skip_values(self.positions, start, tf)?;
            let doc = match self.remap {
                None => doc,
                Some(remap) => match remap.get(doc as usize) {
                    None => return Err(anyhow!("이전 색인의 docid {doc} 가 N 을 넘는다")),
                    Some(&DROPPED) => continue,
                    Some(&new) => new,
                },
            };
            return Ok(Some((doc, tf, &self.positions[start..self.pos])));
        }
    }
}

fn next<'b>(cursor: &mut Option<Cursor<'b>>) -> Result<Option<Posting<'b>>> {
    match cursor {
        Some(cursor) => cursor.next(),
        None => Ok(None),
    }
}

/// `bytes[pos..]` 에서 VByte 값 `count` 개를 건너뛴 위치. 값은 맨 위 비트가 0 인 바이트에서 끝난다.
fn skip_values(bytes: &[u8], mut pos: usize, count: u32) -> Result<usize> {
    let mut left = count;
    while left > 0 {
        let byte = *bytes.get(pos).context("위치 블록이 중간에 끊겼다")?;
        pos += 1;
        if byte < 0x80 {
            left -= 1;
        }
    }
    Ok(pos)
}

/// 단어 하나의 이전·새 포스팅을 합쳐 `docs`·`positions` 에 부호화한다. 합친 df 를 돌려준다.
fn merge_term(
    old: Option<TermPostings<'_>>,
    remap: &[u32],
    new: Option<&TermAcc>,
    docs: &mut Vec<u8>,
    positions: &mut Vec<u8>,
    sum_tf: &mut [u64],
) -> Result<u32> {
    let mut a = old.map(|postings| Cursor::base(postings, remap));
    let mut b = new.map(Cursor::new);
    let (mut x, mut y) = (next(&mut a)?, next(&mut b)?);
    let mut df = 0u32;
    let mut last: Option<u32> = None;
    loop {
        let (doc, tf, bytes) = match (x, y) {
            (None, None) => break,
            (Some(p), None) => {
                x = next(&mut a)?;
                p
            }
            (None, Some(q)) => {
                y = next(&mut b)?;
                q
            }
            (Some(p), Some(q)) => {
                ensure!(
                    p.0 != q.0,
                    "새 docid {} 가 이전 문서와 새 문서에 함께 있다",
                    p.0
                );
                if p.0 < q.0 {
                    x = next(&mut a)?;
                    p
                } else {
                    y = next(&mut b)?;
                    q
                }
            }
        };
        let gap = match last {
            None => doc,
            Some(last) => {
                ensure!(
                    doc > last,
                    "합친 docid 가 엄격 증가가 아니다({last} → {doc})"
                );
                doc - last
            }
        };
        vbyte::encode((gap << 1) | u32::from(tf == 1), docs);
        if tf != 1 {
            vbyte::encode(tf, docs);
        }
        positions.extend_from_slice(bytes);
        *sum_tf
            .get_mut(doc as usize)
            .with_context(|| format!("합친 docid {doc} 가 N 을 넘는다"))? += u64::from(tf);
        df += 1;
        last = Some(doc);
    }
    ensure!(
        docs.len() <= u32::MAX as usize,
        "문서 블록이 4 GiB 를 넘는다"
    );
    Ok(df)
}

/// 이전 단어 하나를 통째로 옮긴다. 새 포스팅이 없고 최종 열에서 빠진 문서가 없을 때다. 문서 블록만 새 docid 로
/// 다시 부호화해 `docs` 에 쓰고 (새 docid, tf)를 `carried` 에 남기며, 위치 블록(`postings.tail[..len]`, 다음 항목
/// 바로 앞까지)은 그대로 돌려준다. 위치 블록이 정확히 Σ tf 개의 값인지(끝 바이트 수와 마지막 바이트)는 확인한다.
/// 빠진 문서를 만나면 `None` 이다(부르는 쪽이 문서마다 합친다).
///
/// 대부분의 단어가 이 길로 간다. 파일 하나를 고치면 그 파일의 옛 글에 든 단어만 문서마다 합친다.
fn carry<'b>(
    postings: TermPostings<'b>,
    len: usize,
    remap: &[u32],
    docs: &mut Vec<u8>,
    carried: &mut Vec<(u32, u32)>,
) -> Result<Option<&'b [u8]>> {
    carried.clear();
    let mut reader = postings.docs();
    let mut last: Option<u32> = None;
    let mut sum = 0u64;
    while let Some((doc, tf)) = reader.next_doc()? {
        let new = match remap.get(doc as usize) {
            None => return Err(anyhow!("이전 색인의 docid {doc} 가 N 을 넘는다")),
            Some(&DROPPED) => return Ok(None),
            Some(&new) => new,
        };
        let gap = match last {
            None => new,
            Some(last) => {
                ensure!(
                    new > last,
                    "옮긴 docid 가 엄격 증가가 아니다({last} → {new})"
                );
                new - last
            }
        };
        vbyte::encode((gap << 1) | u32::from(tf == 1), docs);
        if tf != 1 {
            vbyte::encode(tf, docs);
        }
        carried.push((new, tf));
        sum += u64::from(tf);
        last = Some(new);
    }
    let positions = postings
        .tail
        .get(..len)
        .context("위치 블록이 포스팅 구역 밖으로 나간다")?;
    let values = positions.iter().filter(|&&b| b < 0x80).count() as u64;
    ensure!(
        values == sum && positions.last().is_some_and(|&b| b < 0x80),
        "위치 블록의 값 {values} 개가 tf 합 {sum} 과 맞지 않는다 — 이전 색인이 깨졌다"
    );
    Ok(Some(positions))
}

/// 이전 사전에서 다음 단어를 `key` 에 옮기고 그 포스팅 항목 오프셋을 돌려준다.
fn next_key(stream: &mut fst::map::Stream<'_>, key: &mut Vec<u8>) -> Option<u64> {
    let (term, offset) = stream.next()?;
    key.clear();
    key.extend_from_slice(term);
    Some(offset)
}

/// 이전 색인 `base` 와 새 단어들(`terms`, 사전 순서, 새 docid 로 누적된 것)을 합쳐 사전과 포스팅 구역을 만든다.
/// `doc_lens` 는 최종 열의 문서 길이다(이전 문서는 이전 색인에서 옮긴 값).
pub(super) fn merge(
    base: &Base<'_>,
    terms: Vec<(String, TermAcc)>,
    doc_lens: &[u32],
) -> Result<(Dictionary, Vec<u8>)> {
    let index = base.index;
    let added: usize = terms
        .iter()
        .map(|(_, acc)| acc.docs.len() + acc.positions.len() + 10)
        .sum();
    let mut out = Vec::with_capacity(index.postings.len() + added);
    let mut fst_builder = fst::MapBuilder::memory();
    let mut bytes = PostingBytes::default();
    let mut sum_tf = vec![0u64; doc_lens.len()];
    let mut term_count = 0u32;
    let mut postings = 0u64;
    let (mut doc_block, mut position_block) = (Vec::new(), Vec::new());
    let mut carried = Vec::new();
    let section_len = index.postings.len() as u64;

    // 이전 사전은 한 단어 앞을 내다본다: 다음 항목의 오프셋이 이 항목의 끝이다(통째로 옮기는 길에 쓴다).
    let mut stream = index.fst.stream();
    let (mut key, mut next) = (Vec::new(), Vec::new());
    let mut base_offset = next_key(&mut stream, &mut key);
    let mut next_offset = next_key(&mut stream, &mut next);
    let mut news = terms.into_iter().peekable();
    loop {
        let order = match (base_offset, news.peek()) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), Some((term, _))) => key.as_slice().cmp(term.as_bytes()),
        };
        let old = match (order, base_offset) {
            (Ordering::Less | Ordering::Equal, Some(offset)) => Some(index.postings_at(offset)?),
            _ => None,
        };
        let new = match order {
            Ordering::Greater | Ordering::Equal => news.next(),
            Ordering::Less => None,
        };
        doc_block.clear();
        position_block.clear();
        // 새 포스팅이 없는 이전 단어는 먼저 통째로 옮겨 본다. 최종 열에서 빠진 문서가 있으면 문서마다 합친다.
        let fast = match (old, &new) {
            (Some(postings), None) => {
                let end = next_offset.unwrap_or(section_len);
                let docs_end = section_len - postings.tail.len() as u64;
                let len = end
                    .checked_sub(docs_end)
                    .context("이전 사전의 항목 오프셋이 순서대로가 아니다")?;
                carry(
                    postings,
                    len as usize,
                    &base.remap,
                    &mut doc_block,
                    &mut carried,
                )?
            }
            _ => None,
        };
        let (df, positions): (u32, &[u8]) = match fast {
            Some(positions) => {
                for &(doc, tf) in &carried {
                    *sum_tf
                        .get_mut(doc as usize)
                        .with_context(|| format!("옮긴 docid {doc} 가 N 을 넘는다"))? +=
                        u64::from(tf);
                }
                (carried.len() as u32, positions)
            }
            None => {
                doc_block.clear();
                let df = merge_term(
                    old,
                    &base.remap,
                    new.as_ref().map(|(_, acc)| acc),
                    &mut doc_block,
                    &mut position_block,
                    &mut sum_tf,
                )?;
                (df, &position_block)
            }
        };
        ensure!(
            doc_block.len() <= u32::MAX as usize,
            "문서 블록이 4 GiB 를 넘는다"
        );
        if df > 0 {
            let term: &[u8] = match &new {
                Some((term, _)) => term.as_bytes(),
                None => &key,
            };
            fst_builder
                .insert(term, bytes.postings)
                .map_err(|e| anyhow!("fst 사전: {e}"))?;
            bytes.add(df, doc_block.len(), positions.len());
            vbyte::encode(df, &mut out);
            vbyte::encode(doc_block.len() as u32, &mut out);
            out.extend_from_slice(&doc_block);
            out.extend_from_slice(positions);
            term_count = term_count
                .checked_add(1)
                .context("단어가 2^32 개를 넘는다")?;
            postings += u64::from(df);
        }
        if old.is_some() {
            std::mem::swap(&mut key, &mut next);
            base_offset = next_offset;
            next_offset = next_key(&mut stream, &mut next);
        }
    }
    for (doc, (&dl, &tf)) in doc_lens.iter().zip(&sum_tf).enumerate() {
        ensure!(
            u64::from(dl) == tf,
            "병합한 문서 {doc} 의 Σ tf {tf} 가 길이 {dl} 와 다르다 — 이전 색인이 깨졌다"
        );
    }
    let fst = fst_builder
        .into_inner()
        .map_err(|e| anyhow!("fst 사전: {e}"))?;
    Ok((
        Dictionary {
            fst,
            terms: term_count,
            postings,
            bytes,
        },
        out,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_values_counts_terminators() {
        let mut bytes = Vec::new();
        for value in [0, 127, 128, 300, 1 << 21, u32::MAX] {
            vbyte::encode(value, &mut bytes);
        }
        assert_eq!(skip_values(&bytes, 0, 0).unwrap(), 0);
        assert_eq!(skip_values(&bytes, 0, 2).unwrap(), 2);
        assert_eq!(skip_values(&bytes, 0, 4).unwrap(), 6);
        assert_eq!(skip_values(&bytes, 0, 6).unwrap(), bytes.len());
        assert!(skip_values(&bytes, 0, 7).is_err());
        assert!(skip_values(&bytes[..bytes.len() - 1], 0, 6).is_err());
    }
}
