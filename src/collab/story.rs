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
use crate::model::paragraph::{ColumnBreakType, Paragraph};

/// 글자 모양(글자·문단 끝 embed 속성).
pub const K_CHAR: &str = "c";
/// 문단 모양.
pub const K_PARA: &str = "ps";
/// 스타일.
pub const K_STYLE: &str = "st";
/// 단·쪽 나눔 종류.
pub const K_BREAK: &str = "br";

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
    let mut oi = 0;
    for (i, &ch) in chars.iter().enumerate() {
        while oi < objs.len() && objs[oi].0 <= i {
            let ci = objs[oi].1;
            out.push(Atom::Obj(
                obj_id(ci, &p.controls[ci]),
                ctrl_kind(&p.controls[ci]).into(),
                Attrs::new(),
            ));
            oi += 1;
        }
        let cs = p.char_shape_id_at(i).unwrap_or(0);
        out.push(Atom::Ch(ch, one(K_CHAR, fmt.char_shape(cs))));
    }
    while oi < objs.len() {
        let ci = objs[oi].1;
        out.push(Atom::Obj(
            obj_id(ci, &p.controls[ci]),
            ctrl_kind(&p.controls[ci]).into(),
            Attrs::new(),
        ));
        oi += 1;
    }
    out.push(Atom::End(para_attrs(p, fmt)));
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

/// 문단 목록을 Delta로.
pub fn paras_to_delta(
    paras: &[Paragraph],
    fmt: &dyn Formats,
    obj_id: &mut dyn FnMut(usize, usize, &Control) -> u64,
) -> Delta {
    let mut d = Delta::new();
    for (pi, p) in paras.iter().enumerate() {
        let atoms = para_atoms(p, fmt, &mut |ci, c| obj_id(pi, ci, c));
        atoms_to_delta(&atoms, &mut d);
    }
    d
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
