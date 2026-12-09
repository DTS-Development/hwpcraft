//! 원격 op를 받은 뒤 스토리(문단 목록)를 새 상태에 맞춘다.
//!
//! 문단을 통째로 새로 만들지 않고 문단 모델의 편집 함수(`delete_text_at`·`insert_text_at`·
//! `remove_control`·`insert_control_at`)로 바뀐 곳만 고친다. 그래야 누름틀 범위·탭 폭·묶음 빈칸 같은
//! 곁 자료가 기존 편집과 같은 규칙으로 따라간다.
//!
//! 끝나면 이 문단들을 다시 투영한 결과가 `after`와 정확히 같아야 한다(다르면 다음 차분이 헛 op를 만든다).

use craft_collab_ot::text::{Attrs, Delta};
use std::collections::HashMap;

use super::story::{
    apply_field_ranges, atoms_to_delta, break_type, delta_to_paras, obj_ids, para_atoms, story_controls, without_range_attrs, Atom, Formats,
    StoryError, K_BREAK, K_CHAR, K_PARA, K_STYLE,
};
use crate::model::control::Control;
use crate::model::paragraph::{CharShapeRef, ColumnBreakType, Paragraph};

/// 고친 문단 구간: `start`부터 옛 문단 `removed`개가 새 문단 `inserted`개로 바뀌었다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changed {
    pub start: usize,
    pub removed: usize,
    pub inserted: usize,
}

/// 속성을 뺀 원자 내용.
#[derive(Clone, Copy, PartialEq)]
enum Key {
    Ch(char),
    Obj(u64),
    End,
}

fn key(a: &Atom) -> Key {
    match a {
        Atom::Ch(c, _) => Key::Ch(*c),
        Atom::Obj(id, ..) => Key::Obj(*id),
        Atom::End(_) => Key::End,
    }
}

/// 문단의 원자와 개체 원자마다의 `controls` 색인(같은 순서).
struct OldPara {
    atoms: Vec<Atom>,
    cis: Vec<usize>,
}

fn old_paras(
    paras: &[Paragraph],
    fmt: &dyn Formats,
    before: &Delta,
) -> Result<Vec<OldPara>, StoryError> {
    let ids = obj_ids(before);
    let mut next = ids.iter().copied();
    let mut missing = false;
    let mut out = Vec::with_capacity(paras.len());
    for p in paras {
        let mut cis = Vec::new();
        let atoms = para_atoms(p, fmt, &mut |ci, _| {
            cis.push(ci);
            next.next().unwrap_or_else(|| {
                missing = true;
                0
            })
        });
        out.push(OldPara { atoms, cis });
    }
    // 문서가 옛 상태와 같아야 개체 id를 위치로 붙일 수 있다(누름틀 범위 속성은 빼고 — `without_range_attrs`).
    let mut again = Delta::new();
    for p in &out {
        atoms_to_delta(&p.atoms, &mut again);
    }
    if missing || next.next().is_some() || without_range_attrs(&again) != without_range_attrs(before) {
        #[cfg(test)]
        return Err(StoryError::Bad(format!(
            "문서가 동시 편집 상태와 어긋난다\n문서 {again:?}\n상태 {before:?}"
        )));
        #[cfg(not(test))]
        return Err(StoryError::Bad("문서가 동시 편집 상태와 어긋난다".into()));
    }
    Ok(out)
}

/// `paras`(지금 `before`와 같은 문서)를 `after`에 맞춘다. 새로 나타난 개체는 같은 스토리에서 옮겨 온
/// 것이면 그 개체를, 아니면 `make_obj(id)`로 만든다(못 만들면 오류: 부른 쪽이 다시 맞춘다).
pub fn reconcile(
    paras: &mut Vec<Paragraph>,
    before: &Delta,
    after: &Delta,
    fmt: &dyn Formats,
    make_obj: &mut dyn FnMut(u64) -> Option<(Control, Option<Vec<u8>>)>,
) -> Result<Changed, StoryError> {
    let old = old_paras(paras, fmt, before)?;
    let mut new = delta_to_paras(after)?;
    if new.is_empty() {
        new.push(vec![Atom::End(Attrs::new())]);
    }
    let (no, nn) = (old.len(), new.len());
    let mut k = 0;
    while k < no.min(nn) && old[k].atoms == new[k] {
        k += 1;
    }
    let mut s = 0;
    while s < no.min(nn) - k && old[no - 1 - s].atoms == new[nn - 1 - s] {
        s += 1;
    }
    // 첫 문단(구역 정의가 있다)은 지우지도 뒤로 밀지도 않는다: 맨 앞이 바뀌면 첫 문단을 가운데에 두어
    // 제자리에서 맞추고, 새 문단은 그 뒤에 넣는다.
    if k == 0 && s > 0 && (nn == s || no == s) {
        s -= 1;
    }
    let (mo, mn) = (no - k - s, nn - k - s);
    let m = mo.min(mn);

    // 1단계: 지우기(옮겨 갈 개체는 pool로).
    let mut pool: Pool = HashMap::new();
    let mut spans = Vec::with_capacity(m);
    for i in 0..m {
        let pi = k + i;
        let span = middle(&old[pi].atoms, &new[pi]);
        delete_middle(&mut paras[pi], &old[pi], span, &mut pool);
        spans.push(span);
    }
    for (j, p) in paras.drain(k + m..k + mo).enumerate() {
        let o = &old[k + m + j];
        let mut p = p;
        // 뒤에서부터 빼야 색인이 그대로다.
        for (ai, ci) in obj_positions(o).into_iter().rev() {
            if let Atom::Obj(id, ..) = o.atoms[ai] {
                pool.insert(id, take_control(&mut p, ci));
            }
        }
    }

    // 2단계: 넣기.
    for (i, &(pp, _, nb)) in spans.iter().enumerate() {
        let pi = k + i;
        let atoms = &new[pi];
        insert_atoms(&mut paras[pi], atoms, pp, nb, &mut pool, make_obj)?;
    }
    for j in m..mn {
        let pi = k + j;
        let template = paras
            .get(pi.saturating_sub(1))
            .or_else(|| paras.get(pi))
            .cloned();
        let mut p = template
            .as_ref()
            .map(Paragraph::new_empty_like)
            .unwrap_or_else(Paragraph::new_empty);
        let atoms = &new[pi];
        insert_atoms(&mut p, atoms, 0, atoms.len() - 1, &mut pool, make_obj)?;
        paras.insert(pi, p);
    }
    for i in 0..mn {
        let p = &mut paras[k + i];
        apply_attrs(p, &new[k + i], fmt);
        let sec = p.controls.len() - story_controls(p).len();
        apply_field_ranges(p, &new[k + i], sec);
    }
    Ok(Changed {
        start: k,
        removed: mo,
        inserted: mn,
    })
}

/// 옮겨 가는 개체: 컨트롤과 그 CTRL_DATA 레코드.
type Pool = HashMap<u64, (Control, Option<Vec<u8>>)>;

fn take_control(p: &mut Paragraph, ci: usize) -> (Control, Option<Vec<u8>>) {
    let data = p.ctrl_data_records.get(ci).cloned().flatten();
    // 범위를 여는 누름틀은 끝 자리까지 걷는다(범위는 끝에 원자로 다시 짓는다).
    let ctrl = if p.field_ranges.iter().any(|r| r.control_idx == ci) {
        p.remove_ranged_control(ci)
    } else {
        p.remove_control(ci)
    };
    (ctrl, data)
}

/// (원자 색인, controls 색인) — 개체 원자들.
fn obj_positions(o: &OldPara) -> Vec<(usize, usize)> {
    o.atoms
        .iter()
        .enumerate()
        .filter(|(_, a)| matches!(a, Atom::Obj(..)))
        .map(|(ai, _)| ai)
        .zip(o.cis.iter().copied())
        .collect()
}

/// 옛·새 원자(둘 다 마지막은 문단 끝)의 가운데: `(앞 공통 수, 옛 가운데 끝, 새 가운데 끝)`.
///
/// 글자는 같은 글자 위치의 개체들 "앞" 또는 "뒤 전부"에만 넣을 수 있다. 개체 바로 뒤에 넣을 글자가
/// 있는데 공통 뒷부분도 개체로 시작하면(셋이 같은 글자 위치) 그 뒷부분 머리 개체를 빼서 다시 넣는다.
/// 그 밖에는 개체를 건드리지 않는다(누름틀 범위 같은 곁 자료를 지키려고).
fn middle(old: &[Atom], new: &[Atom]) -> (usize, usize, usize) {
    let (lo, ln) = (old.len() - 1, new.len() - 1);
    let mut pp = 0;
    while pp < lo.min(ln) && key(&old[pp]) == key(&new[pp]) {
        pp += 1;
    }
    let mut ps = 0;
    while ps < lo.min(ln) - pp && key(&old[lo - 1 - ps]) == key(&new[ln - 1 - ps]) {
        ps += 1;
    }
    let suffix_obj = ps > 0 && matches!(new[ln - ps], Atom::Obj(..));
    let text_after_obj = (pp.max(1)..ln - ps)
        .any(|i| matches!(new[i], Atom::Ch(..)) && matches!(new[i - 1], Atom::Obj(..)));
    if suffix_obj && text_after_obj {
        while ps > 0 && matches!(new[ln - ps], Atom::Obj(..)) {
            ps -= 1;
        }
    }
    (pp, lo - ps, ln - ps)
}

fn delete_middle(
    p: &mut Paragraph,
    o: &OldPara,
    (pp, oe, _): (usize, usize, usize),
    pool: &mut Pool,
) {
    if pp == oe {
        return;
    }
    // 개체 먼저(뒤에서부터), 그다음 이어진 글자 한 번에.
    for (ai, ci) in obj_positions(o).into_iter().rev() {
        if (pp..oe).contains(&ai) {
            if let Atom::Obj(id, ..) = o.atoms[ai] {
                pool.insert(id, take_control(p, ci));
            }
        }
    }
    let first = o.atoms[..pp]
        .iter()
        .filter(|a| matches!(a, Atom::Ch(..)))
        .count();
    let n = o.atoms[pp..oe]
        .iter()
        .filter(|a| matches!(a, Atom::Ch(..)))
        .count();
    if n > 0 {
        p.delete_text_at(first, n);
    }
}

/// `atoms[from..to]`를 앞 공통부분 뒤에 왼쪽부터 넣는다.
fn insert_atoms(
    p: &mut Paragraph,
    atoms: &[Atom],
    from: usize,
    to: usize,
    pool: &mut Pool,
    make_obj: &mut dyn FnMut(u64) -> Option<(Control, Option<Vec<u8>>)>,
) -> Result<(), StoryError> {
    let sec_count = p.controls.len() - story_controls(p).len();
    let mut cursor = atoms[..from]
        .iter()
        .filter(|a| matches!(a, Atom::Ch(..)))
        .count();
    let mut objs = atoms[..from]
        .iter()
        .filter(|a| matches!(a, Atom::Obj(..)))
        .count();
    let mut i = from;
    while i < to {
        match &atoms[i] {
            Atom::Ch(..) => {
                let start = i;
                let mut run = String::new();
                while i < to {
                    let Atom::Ch(c, _) = &atoms[i] else { break };
                    run.push(*c);
                    i += 1;
                }
                // 바로 앞이 개체면(같은 글자 위치) 그 뒤에 넣는다.
                let after_obj = start > 0 && matches!(atoms[start - 1], Atom::Obj(..));
                let at = p.insert_text_at_caret(cursor, &run, after_obj);
                cursor = at + run.chars().count();
                continue;
            }
            Atom::Obj(id, ..) => {
                let (ctrl, data) = match pool.remove(id) {
                    Some(moved) => moved,
                    None => make_obj(*id)
                        .ok_or_else(|| StoryError::Bad(format!("개체 {id}를 만들 수 없다")))?,
                };
                // 자동 번호 바로 뒤 공백은 번호 자리표다(파서가 `0x0012`마다 공백 하나를 둔다). 공백을
                // 먼저 두고 그 앞에 번호를 넣어 자리표 꼴로 바꾼다: 번호를 먼저 문단 끝에 넣으면 앞
                // 공백이 자리표로 읽혀 자리가 어긋난다.
                let number = matches!(ctrl, Control::AutoNumber(_))
                    && matches!(atoms.get(i + 1), Some(Atom::Ch(' ', _)));
                let mut at = cursor;
                let space = number && i + 1 < to;
                if space {
                    let after_obj = i > 0 && matches!(atoms[i - 1], Atom::Obj(..));
                    at = p.insert_text_at_caret(cursor, " ", after_obj);
                    i += 1;
                }
                p.insert_control_at(sec_count + objs, at, ctrl, data);
                if number {
                    p.own_number_placeholder(at);
                }
                if space {
                    cursor = at + 1;
                }
                objs += 1;
            }
            Atom::End(_) => {}
        }
        i += 1;
    }
    p.invalidate_layout_inputs();
    Ok(())
}

/// 문단 끝 속성과 글자 모양을 새 원자에 맞춘다.
fn apply_attrs(p: &mut Paragraph, atoms: &[Atom], fmt: &dyn Formats) {
    let Some(Atom::End(end)) = atoms.last() else {
        return;
    };
    if let Some(id) = end.get(K_PARA).and_then(|v| fmt.para_shape_id(v)) {
        p.para_shape_id = id;
    }
    if let Some(id) = end.get(K_STYLE).and_then(|v| fmt.style_id(v)) {
        p.style_id = id;
    }
    let shared = end.get(K_BREAK).and_then(|v| v.as_u64()).map(break_type);
    p.column_type = match shared {
        Some(t) => t,
        // 구역 나눔은 상태에 없다(문단 끝 속성에서 뺐다): 있던 값을 둔다.
        None if p.column_type == ColumnBreakType::Section => ColumnBreakType::Section,
        None => ColumnBreakType::None,
    };

    // 글자마다 모양 번호(없으면 앞 글자, 맨 앞이면 지금 문단 값).
    let mut ids = Vec::new();
    let mut prev = p.char_shape_id_at(0).unwrap_or(0);
    for a in atoms {
        if let Atom::Ch(_, at) = a {
            let id = at
                .get(K_CHAR)
                .and_then(|v| fmt.char_shape_id(v))
                .unwrap_or(prev);
            ids.push(id);
            prev = id;
        }
    }
    let end_id = end
        .get(K_CHAR)
        .and_then(|v| fmt.char_shape_id(v))
        .unwrap_or(prev);
    let mut runs: Vec<CharShapeRef> = Vec::new();
    for (i, &id) in ids.iter().enumerate() {
        if runs.last().map(|r| r.char_shape_id) != Some(id) {
            let start_pos = if i == 0 {
                0
            } else {
                p.char_offsets.get(i).copied().unwrap_or(0)
            };
            runs.push(CharShapeRef {
                start_pos,
                char_shape_id: id,
            });
        }
    }
    if runs.last().map(|r| r.char_shape_id) != Some(end_id) {
        // char_shape_id_at(글자 수)와 같은 위치.
        let start_pos = match (p.char_offsets.last(), p.text.chars().last()) {
            (Some(&last), Some(c)) => last + if (c as u32) > 0xFFFF { 2 } else { 1 },
            _ => 0,
        };
        runs.push(CharShapeRef {
            start_pos,
            char_shape_id: end_id,
        });
    }
    let same = p.char_shapes.len() == runs.len()
        && p.char_shapes
            .iter()
            .zip(&runs)
            .all(|(a, b)| (a.start_pos, a.char_shape_id) == (b.start_pos, b.char_shape_id));
    if !same {
        p.char_shapes = runs;
        p.invalidate_layout_inputs();
    }
}
