//! 본문 투영 기억: 키마다 하는 잡기가 문서의 모든 문단을 다시 투영하지 않게, 지난번과 투영 입력이 같은 문단은
//! 기억해 둔 op를 다시 쓴다(결정 21).
//!
//! 다시 쓰는 조건은 입력이 똑같은 것뿐이다(문단 자리를 맞추는 앞뒤 걷기는 다시 쓸 후보를 고르기만 한다). 그래서
//! 문단을 넣고 지우고 나누고 합쳐도 처음부터 투영한 것과 같다. 서식표가 제자리에서 바뀌면(번호 글자 모양, 붙여넣기
//! 글꼴 칸, 스타일 이름 …) 같은 번호가 다른 열쇠가 되므로, 기억한 문단이 쓰는 번호의 열쇠와 스타일 이름 목록이
//! 지금과 하나라도 다르면 기억을 모두 버린다.

use craft_collab_ot::text::{Delta, Op};
use serde_json::Value;
use std::collections::BTreeMap;

use super::formats::Keys;
use super::story::{break_code, paras_to_delta, Formats};
use crate::model::paragraph::Paragraph;

/// 문단 하나의 투영 입력([`paras_to_delta`]가 읽는 것)과 그 투영. 개체·누름틀이 있는 문단은 기억하지 않는다:
/// 개체 자리는 글자 위치 외에도 여러 값(누름틀 끝, 제목 표시, 개체 종류)에서 정해진다.
#[derive(Clone, Debug)]
struct Para {
    text: String,
    offsets: Vec<u32>,
    shapes: Vec<(u32, u32)>,
    para_shape: u16,
    style: u8,
    br: u8,
    ops: Vec<Op>,
}

impl Para {
    fn same(&self, p: &Paragraph) -> bool {
        cacheable(p)
            && self.para_shape == p.para_shape_id
            && self.style == p.style_id
            && self.br == break_code(p.column_type)
            && self.text == p.text
            && self.offsets == p.char_offsets
            && self.shapes.len() == p.char_shapes.len()
            && self.shapes.iter().zip(&p.char_shapes).all(|(&(at, id), r)| at == r.start_pos && id == r.char_shape_id)
    }
}

fn cacheable(p: &Paragraph) -> bool {
    p.controls.is_empty() && p.field_ranges.is_empty()
}

/// 기억한 칸이 지금 문단의 자리에 맞는가(앞뒤 걷기용): 입력이 같은 문단이거나, 둘 다 기억하지 않는 문단.
fn fits(old: &Option<Para>, p: &Paragraph) -> bool {
    match old {
        Some(c) => c.same(p),
        None => !cacheable(p),
    }
}

/// 구역마다 문단 투영 기억. 기억한 문단이 쓴 서식 번호의 열쇠와 스타일 이름 목록을 함께 둔다.
#[derive(Clone, Debug, Default)]
pub struct BodyMemo {
    secs: Vec<Vec<Option<Para>>>,
    chars: BTreeMap<u32, Value>,
    paras: BTreeMap<u16, Value>,
    styles: Vec<String>,
}

impl BodyMemo {
    /// 이번 잡기에 쓸 기억: 서식 열쇠가 하나라도 달라졌으면 빈 기억.
    pub fn checked(self, keys: &Keys) -> BodyMemo {
        let styles = keys.style_names();
        let same = self.styles == styles
            && self.chars.iter().all(|(&id, v)| keys.char_shape(id) == *v)
            && self.paras.iter().all(|(&id, v)| keys.para_shape(id) == *v);
        if same {
            self
        } else {
            BodyMemo { styles, ..BodyMemo::default() }
        }
    }

    /// 구역 `si`의 본문 투영(개체 id는 0). 지난번과 입력이 같은 문단은 기억한 op를 쓰고, 이번 투영을 다음 잡기에
    /// 쓰도록 기억해 둔다. 구역은 0부터 차례로 부른다.
    pub fn project(&mut self, si: usize, paras: &[Paragraph], keys: &Keys) -> Delta {
        let mut old = self.secs.get_mut(si).map(std::mem::take).unwrap_or_default();
        let (n, m) = (paras.len(), old.len());
        let pre = old.iter().zip(paras).take_while(|(o, p)| fits(o, p)).count();
        let suf = old[pre..]
            .iter()
            .rev()
            .zip(paras[pre..].iter().rev())
            .take_while(|(o, p)| fits(o, p))
            .count();
        let mut d = Delta::new();
        let mut now = Vec::with_capacity(n);
        for (k, p) in paras.iter().enumerate() {
            let at = if k < pre {
                Some(k)
            } else if k >= n - suf {
                Some(k + m - n)
            } else {
                None
            };
            let hit = at.and_then(|i| old[i].take()).filter(|c| c.same(p));
            let entry = match hit {
                Some(c) => Some(c),
                None => {
                    let ops = paras_to_delta(std::slice::from_ref(p), keys, &mut |_, _, _| 0).ops().to_vec();
                    if cacheable(p) {
                        self.remember_keys(p, keys);
                        Some(Para {
                            text: p.text.clone(),
                            offsets: p.char_offsets.clone(),
                            shapes: p.char_shapes.iter().map(|r| (r.start_pos, r.char_shape_id)).collect(),
                            para_shape: p.para_shape_id,
                            style: p.style_id,
                            br: break_code(p.column_type),
                            ops,
                        })
                    } else {
                        for op in ops {
                            d.push(op);
                        }
                        None
                    }
                }
            };
            if let Some(c) = &entry {
                for op in &c.ops {
                    d.push(op.clone());
                }
            }
            now.push(entry);
        }
        if self.secs.len() <= si {
            self.secs.resize_with(si + 1, Vec::new);
        }
        self.secs[si] = now;
        #[cfg(debug_assertions)]
        {
            // 처음부터 투영한 것과 같아야 한다(이 투영은 시험의 투영 문단 수에 넣지 않는다).
            #[cfg(test)]
            let counted = super::story::PROJECTED.with(|c| c.get());
            let full = paras_to_delta(paras, keys, &mut |_, _, _| 0);
            #[cfg(test)]
            super::story::PROJECTED.with(|c| c.set(counted));
            assert!(d == full, "기억으로 이은 본문 투영이 처음부터 투영한 것과 다르다(구역 {si})");
        }
        d
    }

    /// 기억하는 문단이 쓰는 서식 번호의 지금 열쇠(글자 모양이 없는 글자는 0번을 쓴다).
    fn remember_keys(&mut self, p: &Paragraph, keys: &Keys) {
        for id in p.char_shapes.iter().map(|r| r.char_shape_id).chain([0]) {
            self.chars.entry(id).or_insert_with(|| keys.char_shape(id));
        }
        self.paras.entry(p.para_shape_id).or_insert_with(|| keys.para_shape(p.para_shape_id));
    }
}
