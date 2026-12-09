//! 동시 편집 위치(`collab-cursor`의 pos): 스토리 열쇠 + 그 스토리 Delta의 오프셋(UTF-8 바이트, embed 3).
//!
//! 편집기 위치([`Place`], rhwp-studio `DocumentPosition`의 본문·표 칸 부분)와 서로 바꾼다. 본문과 본문 표의 칸
//! (한 겹)만 칸 위치로 싣고, 그보다 깊은 곳(겹친 표·글상자)은 그것을 품은 본문 개체 자리로 싣는다.
//! 받은 변경을 반영하면 같은 스토리의 글 op로 오프셋을 옮긴다([`Delta::transform_position`]).

use craft_collab_ot::text::{Delta, Insert, Op};
use serde::{Deserialize, Serialize};

use super::engine::{body_key, SECS};
use super::state::{HwpDoc, HwpOp};
use super::story::{obj_ids, obj_order};
use super::table::{cell_key, cols_key, rows_key, table_of};
use crate::document_core::DocumentCore;
use crate::model::control::Control;

/// 편집기 위치(글자 오프셋은 문단 글의 글자 번호).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    pub section_index: usize,
    pub paragraph_index: usize,
    pub char_offset: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_para_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_para_index: Option<usize>,
}

/// 스토리 열쇠와 오프셋.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pos {
    pub k: String,
    pub p: usize,
}

/// 상태의 스토리를 빌려 본다(캐럿이 움직일 때마다 구역 글 전체를 복제하지 않게). 없으면 빈 글.
fn story<'a>(st: &'a HwpDoc, key: &str) -> std::borrow::Cow<'a, Delta> {
    match st.text.0.get(key) {
        Some(d) => std::borrow::Cow::Borrowed(d),
        None => std::borrow::Cow::Owned(Delta::default()),
    }
}

/// 편집기 위치를 스토리 위치로. 칸 경로가 한 겹이 아니면 그것을 품은 본문 개체 앞 자리.
pub fn pos_of(st: &HwpDoc, core: &DocumentCore, at: &Place) -> Option<Pos> {
    let sid = *st.seq_ids(SECS).get(at.section_index)?;
    let body = body_key(sid);
    let in_cell = (at.parent_para_index, at.control_index, at.cell_index, at.cell_para_index);
    let (Some(pp), Some(ci), Some(cell), Some(cp)) = in_cell else {
        let p = offset_in(&story(st, &body), at.paragraph_index, at.char_offset)?;
        return Some(Pos { k: body, p });
    };
    let sec = core.document.sections.get(at.section_index)?;
    let i = obj_order(&sec.paragraphs)
        .iter()
        .position(|&x| x == (pp, ci))?;
    let tid = *obj_ids(&story(st, &body)).get(i)?;
    let Control::Table(t) = sec.paragraphs.get(pp)?.controls.get(ci)? else {
        return None;
    };
    let c = t.cells.get(cell)?;
    let rid = *st.seq_ids(&rows_key(tid)).get(usize::from(c.row))?;
    let cid = *st.seq_ids(&cols_key(tid)).get(usize::from(c.col))?;
    let k = cell_key(rid, cid);
    let p = offset_in(&story(st, &k), cp, at.char_offset)?;
    Some(Pos { k, p })
}

/// 스토리 위치를 편집기 위치로. 스토리가 없어졌으면(구역·행·열·표를 지웠다) `None`.
pub fn place_of(st: &HwpDoc, core: &DocumentCore, pos: &Pos) -> Option<Place> {
    let secs = st.seq_ids(SECS);
    if let Some(si) = secs.iter().position(|&s| body_key(s) == pos.k) {
        let (para, off) = place_in(&story(st, &pos.k), pos.p)?;
        return Some(Place {
            section_index: si,
            paragraph_index: para,
            char_offset: off,
            ..Place::default()
        });
    }
    let tid = table_of(st, &pos.k)?;
    let (r, c) = pos.k.strip_prefix("c:")?.split_once('.')?;
    let (r, c) = (r.parse::<u64>().ok()?, c.parse::<u64>().ok()?);
    let row = st.seq_ids(&rows_key(tid)).iter().position(|&x| x == r)?;
    let col = st.seq_ids(&cols_key(tid)).iter().position(|&x| x == c)?;
    for (si, sid) in secs.iter().enumerate() {
        let Some(i) = obj_ids(&story(st, &body_key(*sid)))
            .iter()
            .position(|&o| o == tid)
        else {
            continue;
        };
        let sec = core.document.sections.get(si)?;
        let (pp, ci) = *obj_order(&sec.paragraphs).get(i)?;
        let Control::Table(t) = sec.paragraphs.get(pp)?.controls.get(ci)? else {
            return None;
        };
        let cell = t
            .cells
            .iter()
            .position(|x| usize::from(x.row) == row && usize::from(x.col) == col)?;
        let (cp, off) = place_in(&story(st, &pos.k), pos.p)?;
        return Some(Place {
            section_index: si,
            paragraph_index: pp,
            char_offset: off,
            parent_para_index: Some(pp),
            control_index: Some(ci),
            cell_index: Some(cell),
            cell_para_index: Some(cp),
        });
    }
    None
}

/// 반영한 op(지금 상태 앞 꼴)로 위치들을 옮긴다.
pub fn shift(pos: &mut [Pos], ops: &[HwpOp]) {
    for op in ops {
        let HwpOp::Text(t) = op else { continue };
        for p in pos.iter_mut().filter(|p| p.k == t.key) {
            p.p = t.delta.transform_position(p.p, false);
        }
    }
}

fn is_para_end(ins: &Insert) -> bool {
    matches!(ins, Insert::Embed(v) if v.get("p").is_some())
}

/// `para`번째 문단의 `chars`번째 글자 앞 오프셋(문단 끝을 넘으면 문단 끝 앞).
fn offset_in(d: &Delta, para: usize, chars: usize) -> Option<usize> {
    let (mut cur, mut off, mut n) = (0usize, 0usize, 0usize);
    for op in d.ops() {
        let Op::Insert { ins, .. } = op else { continue };
        match ins {
            Insert::Text(s) if cur == para => {
                for ch in s.chars() {
                    if n == chars {
                        return Some(off);
                    }
                    off += ch.len_utf8();
                    n += 1;
                }
            }
            Insert::Text(s) => off += s.len(),
            e if is_para_end(e) => {
                if cur == para {
                    return Some(off);
                }
                cur += 1;
                off += 3;
            }
            _ => off += 3,
        }
    }
    // 상태에 없는 칸 글(기본 빈 문단).
    (para == 0 && d.ops().is_empty()).then_some(0)
}

/// 오프셋을 (문단 번호, 글자 번호)로. 개체 embed 안쪽은 그 앞 글자 자리.
fn place_in(d: &Delta, at: usize) -> Option<(usize, usize)> {
    let (mut cur, mut off, mut n) = (0usize, 0usize, 0usize);
    let mut last = None;
    for op in d.ops() {
        let Op::Insert { ins, .. } = op else { continue };
        match ins {
            Insert::Text(s) => {
                for ch in s.chars() {
                    if off >= at {
                        return Some((cur, n));
                    }
                    off += ch.len_utf8();
                    n += 1;
                }
            }
            e if is_para_end(e) => {
                if off >= at {
                    return Some((cur, n));
                }
                last = Some((cur, n));
                cur += 1;
                off += 3;
                n = 0;
            }
            _ => off += 3,
        }
    }
    // 끝을 넘으면 마지막 문단 끝. 상태에 없는 칸 글은 빈 문단 하나.
    last.or_else(|| d.ops().is_empty().then_some((0, 0)))
}

#[cfg(test)]
mod tests;
