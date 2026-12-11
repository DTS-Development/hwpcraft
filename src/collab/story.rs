//! 문단 목록(스토리) <-> 서식 텍스트 Delta.
//!
//! 평탄 모델(오프셋은 UTF-8 바이트, embed는 3 = craft-collab-ot 규약):
//! - 글자: `Paragraph.text`의 글자 그대로(탭·줄바꿈 등 글 안 제어 문자 포함). 속성 `c` = 글자 모양.
//! - 개체: `{"o": <개체 id>, "k": <종류>}` embed. 개체는 `text`에 없고 `char_offsets`의 8칸 틈에 있으므로
//!   [`Paragraph::control_text_positions`]가 준 글자 위치 앞에 놓는다(같은 위치면 `controls` 순서).
//! - 문단 끝: `{"p": 1}` embed. 문단 속성(문단 모양 `ps`, 스타일 `st`, 나눔 `br`, 끝 글자 모양 `c`)은
//!   이 embed의 속성이다. 문단 글 안에 줄바꿈이 있어서 `\n`을 문단 끝으로 쓰지 않는다(word와 같음).
//! - 구역 정의(`secd`)와 그 문단 머리의 단 정의(`cold`)는 구역 정보라 스토리에 넣지 않는다.
//!
//! 서식 값(글자·문단 모양, 스타일)을 무엇으로 싣는지는 [`Formats`]가 정한다(번호가 아니라 내용 열쇠로
//! 싣는 것은 서식표 단계에서 바꾼다).

use craft_collab_ot::text::{Attrs, Delta, Insert, Op};
use serde_json::{json, Value};

use crate::model::control::Control;
use crate::model::paragraph::{ColumnBreakType, FieldRange, Paragraph};

/// 글자 모양(글자·문단 끝 embed 속성).
pub const K_CHAR: &str = "c";
/// 문단 모양.
pub const K_PARA: &str = "ps";
/// 스타일.
pub const K_STYLE: &str = "st";
/// 단·쪽 나눔 종류.
pub const K_BREAK: &str = "br";
/// 글자·개체를 품은 누름틀 범위 수(깊이). 개체 id는 잡기 차분에서 지워지므로 깊이로 싣는다: 범위는
/// 여는 개체(`fe`)부터 그보다 깊은 원자가 이어지는 데까지다.
pub const K_FIELD: &str = "f";
/// 범위를 여는 개체(누름틀)의 표지: 값은 짝 끝의 `end_field_id`. 없으면 같은 문단에 범위가 없다.
pub const K_FIELD_END: &str = "fe";
/// 링크 글자의 원래 서식(rhwp 보조 스트림 `hyperlink_format`을 글자마다). 여는 개체에는 `true`(서식
/// 기록이 있다는 표지, 빈 링크도). 글자 편집을 따라가는 값이라 개체 값이 아니라 글자 속성으로 싣는다.
pub const K_LINK_FMT: &str = "lf";

/// 문단 하나를 이루는 원자.
#[derive(Clone, Debug, PartialEq)]
pub enum Atom {
    /// 글자와 그 속성.
    Ch(char, Attrs),
    /// 개체 id, 종류(바뀌지 않는다), 속성.
    Obj(u64, String, Attrs),
    /// 문단 끝과 문단 속성.
    End(Attrs),
}

/// 서식 번호 <-> 상태 값. 거꾸로(`*_id`)는 문서에 맞는 번호가 없으면 `None`.
pub trait Formats {
    fn char_shape(&self, id: u32) -> Value;
    fn para_shape(&self, id: u16) -> Value;
    fn style(&self, id: u8) -> Value;
    fn char_shape_id(&self, v: &Value) -> Option<u32>;
    fn para_shape_id(&self, v: &Value) -> Option<u16>;
    fn style_id(&self, v: &Value) -> Option<u8>;
}

/// 문서의 번호를 그대로 싣는다(한 문서 안의 시험·처음 단계용).
pub struct RawIds;

impl Formats for RawIds {
    fn char_shape(&self, id: u32) -> Value {
        json!(id)
    }
    fn para_shape(&self, id: u16) -> Value {
        json!(id)
    }
    fn style(&self, id: u8) -> Value {
        json!(id)
    }
    fn char_shape_id(&self, v: &Value) -> Option<u32> {
        v.as_u64().and_then(|n| u32::try_from(n).ok())
    }
    fn para_shape_id(&self, v: &Value) -> Option<u16> {
        v.as_u64().and_then(|n| u16::try_from(n).ok())
    }
    fn style_id(&self, v: &Value) -> Option<u8> {
        v.as_u64().and_then(|n| u8::try_from(n).ok())
    }
}

#[derive(Debug, PartialEq)]
pub enum StoryError {
    /// 이해할 수 없는 embed나 속성.
    Bad(String),
}

impl std::fmt::Display for StoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoryError::Bad(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for StoryError {}

pub fn break_code(t: ColumnBreakType) -> u8 {
    match t {
        ColumnBreakType::None => 0,
        ColumnBreakType::Section => 1,
        ColumnBreakType::MultiColumn => 2,
        ColumnBreakType::Page => 3,
        ColumnBreakType::Column => 4,
    }
}

pub fn break_type(code: u64) -> ColumnBreakType {
    match code {
        1 => ColumnBreakType::Section,
        2 => ColumnBreakType::MultiColumn,
        3 => ColumnBreakType::Page,
        4 => ColumnBreakType::Column,
        _ => ColumnBreakType::None,
    }
}

/// `controls[ci]`가 구역 정보(스토리 밖)인가: 구역 정의와, 구역 정의가 있는 문단 머리의 단 정의.
pub fn is_section_level(p: &Paragraph, ci: usize) -> bool {
    match p.controls.get(ci) {
        Some(Control::SectionDef(_)) => true,
        Some(Control::ColumnDef(_)) => {
            p.controls[..ci]
                .iter()
                .all(|c| matches!(c, Control::SectionDef(_) | Control::ColumnDef(_)))
                && p.controls
                    .iter()
                    .any(|c| matches!(c, Control::SectionDef(_)))
        }
        _ => false,
    }
}

/// 스토리에 들어가는 개체 번호들(`controls` 색인)을 문서 순서대로.
pub fn story_controls(p: &Paragraph) -> Vec<usize> {
    (0..p.controls.len())
        .filter(|&ci| !is_section_level(p, ci))
        .collect()
}

/// 개체 종류 이름(embed `k`). 차분이 지운 개체 자리를 다른 종류의 개체와 맞추지 않게 한다.
pub fn ctrl_kind(c: &Control) -> &'static str {
    match c {
        Control::SectionDef(_) => "secd",
        Control::ColumnDef(_) => "cold",
        Control::Table(_) => "tbl",
        Control::Shape(_) => "shape",
        Control::Picture(_) => "pic",
        Control::Header(_) => "head",
        Control::Footer(_) => "foot",
        Control::Footnote(_) => "fn",
        Control::Endnote(_) => "en",
        Control::AutoNumber(_) => "atno",
        Control::NewNumber(_) => "nwno",
        Control::PageNumberPos(_) => "pgnp",
        Control::Bookmark(_) => "bokm",
        Control::IndexMark(_) => "idxm",
        Control::PageNumCtrl(_) => "pgct",
        Control::Hyperlink(_) => "hlk",
        Control::Ruby(_) => "tdut",
        Control::CharOverlap(_) => "tcps",
        Control::PageHide(_) => "pghd",
        Control::HiddenComment(_) => "tcmt",
        Control::Equation(_) => "eqed",
        Control::Field(_) => "field",
        _ => "etc",
    }
}

fn one(key: &str, v: Value) -> Attrs {
    let mut a = Attrs::new();
    a.insert(key.to_string(), v);
    a
}

/// 스토리 개체의 (글자 위치, controls 색인)을 스토리에 나오는 차례로.
fn obj_places(p: &Paragraph, n: usize) -> Vec<(usize, usize)> {
    let positions = p.control_text_positions();
    let mut objs: Vec<(usize, usize)> = story_controls(p)
        .into_iter()
        .map(|ci| (positions.get(ci).copied().unwrap_or(n).min(n), ci))
        .collect();
    // 같은 위치면 controls 순서(안정 정렬).
    objs.sort_by_key(|&(pos, _)| pos);
    objs
}

/// 문단 목록의 스토리 개체 (문단, controls 색인)을 스토리 embed 차례로.
pub fn obj_order(paras: &[Paragraph]) -> Vec<(usize, usize)> {
    paras
        .iter()
        .enumerate()
        .flat_map(|(pi, p)| {
            obj_places(p, p.text.chars().count())
                .into_iter()
                .map(move |(_, ci)| (pi, ci))
        })
        .collect()
}

/// 문단 하나를 원자로. `obj_id(ci, 개체)`가 스토리 개체의 id를 정한다(문서 순서로 불린다).
pub fn para_atoms(
    p: &Paragraph,
    fmt: &dyn Formats,
    obj_id: &mut dyn FnMut(usize, &Control) -> u64,
) -> Vec<Atom> {
    let chars: Vec<char> = p.text.chars().collect();
    let objs = obj_places(p, chars.len());

    let mut out = Vec::with_capacity(chars.len() + objs.len() + 1);
    // 개체 원자마다 (원자 색인, controls 색인, id).
    let mut placed = Vec::with_capacity(objs.len());
    let mut char_at = Vec::with_capacity(chars.len());
    let mut oi = 0;
    let mut push_obj = |out: &mut Vec<Atom>, ci: usize| {
        let id = obj_id(ci, &p.controls[ci]);
        placed.push((out.len(), ci, id));
        out.push(Atom::Obj(id, ctrl_kind(&p.controls[ci]).into(), Attrs::new()));
    };
    for (i, &ch) in chars.iter().enumerate() {
        while oi < objs.len() && objs[oi].0 <= i {
            push_obj(&mut out, objs[oi].1);
            oi += 1;
        }
        let cs = p.char_shape_id_at(i).unwrap_or(0);
        char_at.push(out.len());
        out.push(Atom::Ch(ch, one(K_CHAR, fmt.char_shape(cs))));
    }
    while oi < objs.len() {
        push_obj(&mut out, objs[oi].1);
        oi += 1;
    }
    mark_fields(p, &mut out, &objs, &placed, &char_at);
    out.push(Atom::End(para_attrs(p, fmt)));
    out
}

/// 누름틀 범위를 원자 속성으로: 여는 개체에 `fe`, 범위 안의 글자·개체에 `f`(품은 범위 수).
///
/// 개체가 범위 안인지는 저장기가 끝 자리를 내는 차례로 정한다(`serializer::body_text`): 글자가 있는
/// 범위는 시작 자리부터 끝 글자 앞까지가 안이고 끝 글자 위치의 개체는 밖이다. 빈 범위와 문단 끝에서
/// 닫는 범위는 끝 자리의 개체 중 `control_idx + inner_slot_count`까지가 안이다(그 개체가 끝 자리에
/// 없으면 끝 자리 개체 전부). 그래서 파서가 센 값과 편집이 남긴 값이
/// 달라도 같은 스트림이면 같은 원자가 된다.
fn mark_fields(
    p: &Paragraph,
    out: &mut [Atom],
    objs: &[(usize, usize)],
    placed: &[(usize, usize, u64)],
    char_at: &[usize],
) {
    let mut depth = vec![0u64; out.len()];
    for fr in &p.field_ranges {
        let Some(&(at, ..)) = placed.iter().find(|(_, ci, _)| *ci == fr.control_idx) else {
            continue;
        };
        let chars = char_at
            .get(fr.start_char_idx..fr.end_char_idx.min(char_at.len()))
            .unwrap_or_default();
        let link = match &p.controls[fr.control_idx] {
            Control::Field(f) => f
                .hyperlink_format
                .as_ref()
                .filter(|h| h.valid_for(chars.len()))
                .map(|h| h.char_formats()),
            _ => None,
        };
        if let Atom::Obj(_, _, a) = &mut out[at] {
            a.insert(K_FIELD_END.into(), json!(fr.end_field_id));
            if link.is_some() {
                a.insert(K_LINK_FMT.into(), json!(true));
            }
        }
        for (&at, f) in chars.iter().zip(link.into_iter().flatten()) {
            if let Atom::Ch(_, a) = &mut out[at] {
                a.insert(K_LINK_FMT.into(), f);
            }
        }
        let (start, end, last) = (
            fr.start_char_idx,
            fr.end_char_idx,
            fr.control_idx + fr.inner_slot_count,
        );
        // 빈 범위와 문단 끝 범위는 끝 자리의 개체 중 `control_idx + inner_slot_count`까지가 안이다. 그
        // 개체가 끝 자리에 없으면(편집이 남긴 값) 저장기는 끝 자리의 개체를 다 지나서 닫는다.
        let tail = start == end || end == char_at.len();
        let last_at_end = objs.iter().any(|&(pos, ci)| ci == last && pos == end);
        let inside = objs.iter().zip(placed).filter(|((pos, ci), _)| {
            let pos = *pos;
            fr.control_idx < *ci
                && if tail && pos == end {
                    !last_at_end || *ci <= last
                } else {
                    // 끝 글자가 있으면 끝 자리는 그 위치의 무엇보다 먼저 닫힌다.
                    (start..end).contains(&pos)
                }
        });
        for at in chars
            .iter()
            .copied()
            .chain(inside.map(|(_, (at, ..))| *at))
        {
            depth[at] += 1;
        }
    }
    for (at, d) in depth.into_iter().enumerate() {
        if d > 0 {
            if let Atom::Ch(_, a) | Atom::Obj(_, _, a) = &mut out[at] {
                a.insert(K_FIELD.into(), json!(d));
            }
        }
    }
}

/// 원자의 누름틀 범위 속성으로 문단의 `field_ranges`(와 원시 갭)를 맞춘다. `sec`는 스토리 밖 머리
/// 컨트롤(구역·단 정의) 수. 같은 원자에서 늘 같은 범위가 나온다(받은 쪽마다 같다).
///
/// 범위는 여는 개체(`fe`)에서 시작해 더 얕은 글자(또는 더 얕은 여는 개체, 문단 끝)에서 닫힌다. 개체는
/// 범위를 닫지 않는다(동시에 넣은 개체가 링크를 끊지 않게). 여는 개체 없이 남은 깊이는 버린다.
pub fn apply_field_ranges(p: &mut Paragraph, atoms: &[Atom], sec: usize) {
    let mut positions = p.control_text_positions();
    positions.resize(p.controls.len(), 0);
    // (범위, 안에 든 마지막 개체의 controls 색인, 링크 글자 서식 — 표지가 있을 때)
    type Open = (FieldRange, usize, Option<Vec<Option<Value>>>);
    let mut done: Vec<Open> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let (mut chars, mut k) = (0usize, 0usize);
    for a in atoms {
        let at = match a {
            Atom::Ch(_, at) | Atom::Obj(_, _, at) => at,
            Atom::End(_) => break,
        };
        let d = at.get(K_FIELD).and_then(Value::as_u64).unwrap_or(0) as usize;
        let opens = at.get(K_FIELD_END).and_then(Value::as_u64);
        if matches!(a, Atom::Ch(..)) || opens.is_some() {
            while open.len() > d {
                done.extend(open.pop());
            }
        }
        match a {
            Atom::Ch(..) => {
                chars += 1;
                for (r, _, link) in &mut open {
                    r.end_char_idx = chars;
                    if let Some(l) = link {
                        l.push(at.get(K_LINK_FMT).cloned());
                    }
                }
            }
            _ => {
                let ci = sec + k;
                k += 1;
                if let Some(slot) = positions.get_mut(ci) {
                    *slot = chars;
                }
                for (_, last, _) in open.iter_mut().take(d) {
                    *last = ci;
                }
                if let Some(e) = opens {
                    let r = FieldRange {
                        start_char_idx: chars,
                        end_char_idx: chars,
                        control_idx: ci,
                        end_field_id: e as u32,
                        inner_slot_count: 0,
                    };
                    let link = at.get(K_LINK_FMT).is_some().then(Vec::new);
                    open.push((r, ci, link));
                }
            }
        }
    }
    done.append(&mut open);
    let mut ranges: Vec<FieldRange> = Vec::with_capacity(done.len());
    for (mut r, last, link) in done {
        r.inner_slot_count = last - r.control_idx;
        if let Some(Control::Field(f)) = p.controls.get_mut(r.control_idx) {
            f.hyperlink_format = link.and_then(|l| link_format(&l)).map(Box::new);
        }
        ranges.push(r);
    }
    ranges.sort_by_key(|r| r.control_idx);
    if ranges.is_empty() && p.field_ranges.is_empty() {
        return;
    }
    p.set_field_ranges(ranges, &positions);
}

/// 링크 글자 서식들로 원래 서식 기록을 짓는다. 서식 없는 글자(동시 편집으로 링크 안에 든 글자)는 앞
/// 글자(맨 앞이면 처음 있는 글자) 서식을 잇는다 — 링크 안에 글자를 넣을 때와 같은 규칙.
fn link_format(l: &[Option<Value>]) -> Option<crate::model::hyperlink_format::OriginalFormat> {
    let mut prev = l.iter().flatten().next().cloned();
    if prev.is_none() && !l.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(l.len());
    for f in l {
        if let Some(f) = f {
            prev = Some(f.clone());
        }
        out.extend(prev.clone());
    }
    crate::model::hyperlink_format::OriginalFormat::from_char_formats(&out)
}

/// 누름틀 범위 속성(`f`·`fe`·`lf`)을 뺀 차분. 범위 속성은 원자 수·차례를 바꾸지 않고, 동시 편집이 만든
/// 상태 중에는 문서가 그대로 담지 못하는 것(글자가 있는 범위의 끝 글자 뒤 개체가 범위 안)이 있다. 그런
/// 상태를 거쳐 가는 묶음을 반영할 때 개체 id를 자리로 맞추는 비교는 이 속성을 보지 않는다(반영 뒤
/// 맞춤은 내 편집으로 보낸다).
pub fn without_range_attrs(d: &Delta) -> Delta {
    let mut out = Delta::new();
    for op in d.ops() {
        match op {
            Op::Insert { ins, attrs } => {
                let attrs = attrs.as_ref().and_then(|a| {
                    let mut a = a.clone();
                    for k in [K_FIELD, K_FIELD_END, K_LINK_FMT] {
                        a.remove(k);
                    }
                    opt(&a)
                });
                out.push(Op::Insert {
                    ins: ins.clone(),
                    attrs,
                });
            }
            _ => out.push(op.clone()),
        }
    }
    out
}

/// 문단 끝 embed의 속성.
pub fn para_attrs(p: &Paragraph, fmt: &dyn Formats) -> Attrs {
    let mut a = Attrs::new();
    a.insert(K_PARA.into(), fmt.para_shape(p.para_shape_id));
    a.insert(K_STYLE.into(), fmt.style(p.style_id));
    // 구역 나눔(1)은 구역 정의에 딸린 것이라(저장·다시 열기에서도 첫 문단에 붙는다) 싣지 않는다.
    let br = break_code(p.column_type);
    if br != 0 && br != 1 {
        a.insert(K_BREAK.into(), json!(br));
    }
    let end_cs = p.char_shape_id_at(p.text.chars().count()).unwrap_or(0);
    a.insert(K_CHAR.into(), fmt.char_shape(end_cs));
    a
}

fn opt(a: &Attrs) -> Option<Attrs> {
    (!a.is_empty()).then(|| a.clone())
}

/// 원자들을 Delta(삽입만)로. 같은 속성의 이웃 글자는 한 삽입으로 묶는다.
pub fn atoms_to_delta(atoms: &[Atom], d: &mut Delta) {
    let mut run = String::new();
    let mut run_attrs: Option<&Attrs> = None;
    let flush = |d: &mut Delta, run: &mut String, attrs: Option<&Attrs>| {
        if !run.is_empty() {
            let taken = std::mem::take(run);
            *d = std::mem::take(d).insert(&taken, attrs.and_then(opt));
        }
    };
    for a in atoms {
        match a {
            Atom::Ch(c, attrs) => {
                if run_attrs != Some(attrs) {
                    flush(d, &mut run, run_attrs);
                    run_attrs = Some(attrs);
                }
                run.push(*c);
            }
            Atom::Obj(id, kind, attrs) => {
                flush(d, &mut run, run_attrs);
                run_attrs = None;
                *d = std::mem::take(d).insert_embed(json!({ "o": id, "k": kind }), opt(attrs));
            }
            Atom::End(attrs) => {
                flush(d, &mut run, run_attrs);
                run_attrs = None;
                *d = std::mem::take(d).insert_embed(json!({ "p": 1 }), opt(attrs));
            }
        }
    }
    flush(d, &mut run, run_attrs);
}

#[cfg(test)]
thread_local! {
    /// [`paras_to_delta`]가 투영한 문단 수(시험용).
    pub(crate) static PROJECTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 문단 목록을 Delta로.
pub fn paras_to_delta(
    paras: &[Paragraph],
    fmt: &dyn Formats,
    obj_id: &mut dyn FnMut(usize, usize, &Control) -> u64,
) -> Delta {
    #[cfg(test)]
    PROJECTED.with(|c| c.set(c.get() + paras.len()));
    let mut d = Delta::new();
    for (pi, p) in paras.iter().enumerate() {
        if p.field_ranges.is_empty() {
            para_delta(p, fmt, &mut |ci, c| obj_id(pi, ci, c), &mut d);
        } else {
            let atoms = para_atoms(p, fmt, &mut |ci, c| obj_id(pi, ci, c));
            atoms_to_delta(&atoms, &mut d);
        }
    }
    #[cfg(debug_assertions)]
    {
        // 빠른 길이 원자 길과 같은 Delta를 내는지 본다(id는 0으로 견준다).
        let slow = |paras: &[Paragraph]| {
            let mut d = Delta::new();
            for p in paras {
                atoms_to_delta(&para_atoms(p, fmt, &mut |_, _| 0), &mut d);
            }
            d
        };
        let mut fast = Delta::new();
        for p in paras {
            if p.field_ranges.is_empty() {
                para_delta(p, fmt, &mut |_, _| 0, &mut fast);
            } else {
                atoms_to_delta(&para_atoms(p, fmt, &mut |_, _| 0), &mut fast);
            }
        }
        debug_assert_eq!(fast, slow(paras), "빠른 문단 변환이 원자 변환과 다르다");
    }
    d
}

/// 누름틀 범위가 없는 문단을 원자 없이 바로 Delta로(키마다 문서 전체를 바꾸므로 글자마다 속성을 짓지 않는다).
/// `atoms_to_delta(para_atoms(..))`와 같은 Delta를 낸다: 개체는 그 위치의 글자 앞, 같은 속성의 이웃 글자는
/// `Delta::push`가 한 삽입으로 합친다.
fn para_delta(
    p: &Paragraph,
    fmt: &dyn Formats,
    obj_id: &mut dyn FnMut(usize, &Control) -> u64,
    d: &mut Delta,
) {
    let n = p.text.chars().count();
    let objs = obj_places(p, n);
    let mut oi = 0;
    let mut run = String::new();
    let mut run_cs: Option<u32> = None;
    let mut run_attrs: Option<Attrs> = None;
    let flush = |d: &mut Delta, run: &mut String, attrs: &Option<Attrs>| {
        if !run.is_empty() {
            d.push(Op::Insert {
                ins: Insert::Text(std::mem::take(run)),
                attrs: attrs.clone(),
            });
        }
    };
    let mut put_obj = |d: &mut Delta, ci: usize| {
        let id = obj_id(ci, &p.controls[ci]);
        d.push(Op::Insert {
            ins: Insert::Embed(json!({ "o": id, "k": ctrl_kind(&p.controls[ci]) })),
            attrs: None,
        });
    };
    for (i, ch) in p.text.chars().enumerate() {
        if oi < objs.len() && objs[oi].0 <= i {
            flush(d, &mut run, &run_attrs);
            while oi < objs.len() && objs[oi].0 <= i {
                put_obj(d, objs[oi].1);
                oi += 1;
            }
        }
        let cs = p.char_shape_id_at(i).unwrap_or(0);
        if run_cs != Some(cs) {
            flush(d, &mut run, &run_attrs);
            run_cs = Some(cs);
            run_attrs = opt(&one(K_CHAR, fmt.char_shape(cs)));
        }
        run.push(ch);
    }
    flush(d, &mut run, &run_attrs);
    while oi < objs.len() {
        put_obj(d, objs[oi].1);
        oi += 1;
    }
    d.push(Op::Insert {
        ins: Insert::Embed(json!({ "p": 1 })),
        attrs: opt(&para_attrs(p, fmt)),
    });
}

/// 삽입만 있는 Delta(스토리 문서)를 문단별 원자로. 끝에 문단 끝이 없으면 빈 속성의 문단 끝으로 닫는다
/// (동시 편집으로 마지막 문단 끝이 지워질 수 있다).
pub fn delta_to_paras(d: &Delta) -> Result<Vec<Vec<Atom>>, StoryError> {
    let mut paras = Vec::new();
    let mut cur = Vec::new();
    for op in d.ops() {
        let Op::Insert { ins, attrs } = op else {
            return Err(StoryError::Bad(
                "스토리 문서에 삽입이 아닌 op가 있다".into(),
            ));
        };
        let attrs = attrs.clone().unwrap_or_default();
        match ins {
            Insert::Text(s) => cur.extend(s.chars().map(|c| Atom::Ch(c, attrs.clone()))),
            Insert::Embed(v) => {
                if let Some(id) = v.get("o").and_then(Value::as_u64) {
                    let kind = v.get("k").and_then(Value::as_str).unwrap_or_default();
                    cur.push(Atom::Obj(id, kind.into(), attrs));
                } else if v.get("p").is_some() {
                    cur.push(Atom::End(attrs));
                    paras.push(std::mem::take(&mut cur));
                } else {
                    return Err(StoryError::Bad(format!("모르는 embed {v}")));
                }
            }
        }
    }
    if !cur.is_empty() {
        cur.push(Atom::End(Attrs::new()));
        paras.push(cur);
    }
    Ok(paras)
}

/// 스토리 Delta의 개체 id를 나타나는 순서대로.
pub fn obj_ids(d: &Delta) -> Vec<u64> {
    d.ops()
        .iter()
        .filter_map(|op| match op {
            Op::Insert {
                ins: Insert::Embed(v),
                ..
            } => v.get("o").and_then(Value::as_u64),
            _ => None,
        })
        .collect()
}

/// 스토리 Delta의 (개체 id, 종류)를 나타나는 순서대로.
pub fn obj_kinds(d: &Delta) -> Vec<(u64, String)> {
    d.ops()
        .iter()
        .filter_map(|op| match op {
            Op::Insert {
                ins: Insert::Embed(v),
                ..
            } => Some((
                v.get("o").and_then(Value::as_u64)?,
                v.get("k")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests;
