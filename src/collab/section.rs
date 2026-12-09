//! 구역 정보 레지스터 `sec:<구역 id>:<이름>`.
//!
//! 용지 크기·여백은 값마다, 구역 정의는 감추기 비트와 값마다 레지스터 하나라 서로 다른 값을 동시에
//! 고치면 둘 다 남는다. 쪽 테두리/배경 목록과 구역 머리 단 정의는 통째로 이긴다. 값은 저장본
//! 레코드와 같은 숫자·바이트이고, 서식표 참조(개요 번호·테두리/배경)는 내용 열쇠다.
//!
//! 싣지 않는 것: 각주·미주 모양, 바탕쪽, 문서 시작 번호(`doc_properties`) — 바꾸는 편집 명령이 없다.

use base64::Engine as _;
use serde_json::{json, Value};

use super::formats::{Keys, Tbl};
use super::story::is_section_level;
use crate::model::control::Control;
use crate::model::document::{Section, SectionDef};
use crate::model::page::ColumnDef;
use crate::model::paragraph::Paragraph;
use crate::parser::body_text::{
    parse_column_def_ctrl, parse_page_border_fill, parse_page_def, parse_section_def,
};
use crate::serializer::control::{
    column_def_payload, section_def_payload, serialize_page_border_fill, serialize_page_def,
};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// 구역 레지스터 접두.
pub const SEC_PREFIX: &str = "sec:";

/// 용지(PAGE_DEF) 값 이름: 레코드의 u32 열 개 차례.
const PAGE: [&str; 10] = ["w", "h", "ml", "mr", "mt", "mb", "mh", "mf", "mg", "pa"];
/// 구역 정의 flags의 감추기 비트(첫 쪽 머리말·꼬리말·바탕쪽·테두리·배경, 빈 줄).
const HIDE: [(&str, u32); 6] = [
    ("hh", 0x1),
    ("hf", 0x2),
    ("hm", 0x4),
    ("hb", 0x8),
    ("hfi", 0x10),
    ("hel", 0x8_0000),
];
const HIDE_MASK: u32 = 0x1f | 0x8_0000;
/// 구역 정의 나머지 값(레코드 차례): 남은 flags, 단 간격, 줄·글자 격자, 기본 탭, 개요 번호, 쪽·그림·표·수식
/// 시작 번호, 뒤 바이트.
const DEF: [&str; 11] = [
    "fl", "csp", "lg", "cg", "tab", "nb", "pn", "pic", "tbl", "eq", "dx",
];

/// 구역 레지스터 이름 전부.
pub fn sec_props() -> impl Iterator<Item = &'static str> {
    PAGE.into_iter()
        .chain(HIDE.iter().map(|h| h.0))
        .chain(DEF)
        .chain(["bd", "col"])
}

pub fn sec_reg(sid: u64, name: &str) -> String {
    format!("{SEC_PREFIX}{sid}:{name}")
}

/// `sec:<id>:…` 키의 구역 id.
pub fn sec_of(key: &str) -> Option<u64> {
    key.strip_prefix(SEC_PREFIX)?.split(':').next()?.parse().ok()
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// 구역의 값들(이름, 값). 저장본 레코드에서 읽어 다시 열었을 때와 같은 값이다.
pub fn sec_values(sec: &Section, keys: &Keys) -> Vec<(&'static str, Value)> {
    let sd = &sec.section_def;
    let mut out = Vec::new();
    let page = serialize_page_def(&sd.page_def);
    for (i, name) in PAGE.into_iter().enumerate() {
        out.push((name, json!(u32_at(&page, i * 4))));
    }
    let def = section_def_payload(sd);
    let flags = u32_at(&def, 0);
    for (name, bit) in HIDE {
        out.push((name, json!(flags & bit != 0)));
    }
    out.push(("fl", json!(flags & !HIDE_MASK)));
    out.push(("csp", json!(u16_at(&def, 4) as i16)));
    out.push(("lg", json!(u16_at(&def, 6) as i16)));
    out.push(("cg", json!(u16_at(&def, 8) as i16)));
    out.push(("tab", json!(u32_at(&def, 10))));
    out.push(("nb", keys.ref1(Tbl::Numbering, u16_at(&def, 14))));
    out.push(("pn", json!(u16_at(&def, 16))));
    out.push(("pic", json!(u16_at(&def, 18))));
    out.push(("tbl", json!(u16_at(&def, 20))));
    out.push(("eq", json!(u16_at(&def, 22))));
    out.push(("dx", json!(B64.encode(&def[24..]))));
    let bd: Vec<Value> = std::iter::once(&sd.page_border_fill)
        .chain(&sd.extra_page_border_fills)
        .map(|pbf| {
            let mut rec = serialize_page_border_fill(pbf);
            rec[12..14].fill(0);
            json!({"rec": B64.encode(rec), "bf": keys.ref1(Tbl::Border, pbf.border_fill_id)})
        })
        .collect();
    out.push(("bd", Value::Array(bd)));
    out.push(("col", col_value(sec)));
    out
}

/// 값 안의 서식 열쇠(개요 번호·테두리/배경).
pub fn sec_refs(name: &str, v: &Value, out: &mut Vec<String>) {
    let mut add = |x: &Value| {
        if let Some(s) = x.as_str() {
            out.push(s.to_string());
        }
    };
    match name {
        "nb" => add(v),
        "bd" => v.as_array().into_iter().flatten().for_each(|b| add(&b["bf"])),
        _ => {}
    }
}

/// 구역 머리 단 정의(구역 정의와 같은 문단 머리).
fn head_column(paras: &[Paragraph]) -> Option<usize> {
    let p = paras.first()?;
    (0..p.controls.len())
        .find(|&ci| matches!(p.controls[ci], Control::ColumnDef(_)) && is_section_level(p, ci))
}

/// 구역 머리 단 정의 값. 구역에 단 정의가 하나도 없으면 저장할 때 붙이는 기본 한 단이다.
fn col_value(sec: &Section) -> Value {
    let rec = |cd: &ColumnDef| json!({"rec": B64.encode(column_def_payload(cd))});
    if let Some(ci) = head_column(&sec.paragraphs) {
        if let Control::ColumnDef(cd) = &sec.paragraphs[0].controls[ci] {
            return rec(cd);
        }
    }
    let none = !sec
        .paragraphs
        .iter()
        .any(|p| p.controls.iter().any(|c| matches!(c, Control::ColumnDef(_))));
    let pd = &sec.section_def.page_def;
    if none && pd.width > 0 && pd.height > 0 {
        return rec(&ColumnDef {
            column_count: 1,
            same_width: true,
            ..Default::default()
        });
    }
    Value::Null
}

fn get<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, String> {
    serde_json::from_value(v.clone()).map_err(|e| format!("구역 값 {v}: {e}"))
}

fn bytes(v: &Value) -> Result<Vec<u8>, String> {
    B64.decode(v.as_str().unwrap_or_default())
        .map_err(|e| e.to_string())
}

/// 참조 값 -> 이 문서 번호(1부터, 0 = 없음).
fn ref_id(t: Tbl, v: &Value, keys: &Keys) -> Result<u16, String> {
    match v {
        Value::Null => Ok(0),
        Value::String(s) => keys
            .find(t, s)
            .map(|i| i as u16 + 1)
            .ok_or_else(|| format!("서식 열쇠 {s}가 없다")),
        v => get(v),
    }
}

/// 상태 값(`reg`: 이름 -> 상태에 있으면 그 값)을 구역에 쓴다. 바뀐 이름들을 돌려준다.
///
/// 구역 정의는 두 벌(구역의 것과 첫 문단 컨트롤)이라 둘 다 쓴다: 조판은 앞의 것을, 저장은 뒤의 것을 본다.
pub fn put_section(
    sec: &mut Section,
    reg: &dyn Fn(&str) -> Option<Value>,
    keys: &Keys,
) -> Result<Vec<&'static str>, String> {
    let now: Vec<(&'static str, Value)> = sec_values(sec, keys);
    let mut changed = Vec::new();
    let mut val = std::collections::HashMap::new();
    for (name, cur) in now {
        let v = match reg(name) {
            Some(v) if v != cur => {
                changed.push(name);
                v
            }
            _ => cur,
        };
        val.insert(name, v);
    }
    if changed.is_empty() {
        return Ok(changed);
    }
    // 용지와 구역 정의는 레코드 바이트로 되짜서 파서로 푼다(다시 열 때와 같은 값).
    let mut page = Vec::new();
    for name in PAGE {
        page.extend(get::<u32>(&val[name])?.to_le_bytes());
    }
    let mut flags: u32 = get(&val["fl"])?;
    for (name, bit) in HIDE {
        if get::<bool>(&val[name])? {
            flags |= bit;
        }
    }
    let mut def = flags.to_le_bytes().to_vec();
    for name in ["csp", "lg", "cg"] {
        def.extend(get::<i16>(&val[name])?.to_le_bytes());
    }
    def.extend(get::<u32>(&val["tab"])?.to_le_bytes());
    def.extend(ref_id(Tbl::Numbering, &val["nb"], keys)?.to_le_bytes());
    for name in ["pn", "pic", "tbl", "eq"] {
        def.extend(get::<u16>(&val[name])?.to_le_bytes());
    }
    def.extend(bytes(&val["dx"])?);
    let mut n = parse_section_def(&def, &[], 0);
    n.page_def = parse_page_def(&page);
    let mut borders = Vec::new();
    for b in val["bd"].as_array().into_iter().flatten() {
        let mut pbf = parse_page_border_fill(&bytes(&b["rec"])?);
        pbf.border_fill_id = ref_id(Tbl::Border, &b["bf"], keys)?;
        borders.push(pbf);
    }
    let mut borders = borders.into_iter();
    n.page_border_fill = borders.next().unwrap_or_default();
    n.extra_page_border_fills = borders.collect();

    put_def(&mut sec.section_def, &n);
    if let Some(p) = sec.paragraphs.first_mut() {
        if let Some(Control::SectionDef(sd)) = p
            .controls
            .iter_mut()
            .find(|c| matches!(c, Control::SectionDef(_)))
        {
            put_def(sd, &n);
        }
    }
    if changed.contains(&"col") {
        put_col(sec, &val["col"])?;
    }
    sec.raw_stream = None;
    Ok(changed)
}

/// 상태가 정하는 구역 정의 값만 옮긴다(바탕쪽·각주 모양·HWPX 전용 값 등은 그대로).
fn put_def(dst: &mut SectionDef, n: &SectionDef) {
    dst.flags = n.flags;
    dst.column_spacing = n.column_spacing;
    dst.line_grid = n.line_grid;
    dst.char_grid = n.char_grid;
    dst.default_tab_spacing = n.default_tab_spacing;
    dst.outline_numbering_id = n.outline_numbering_id;
    dst.page_num = n.page_num;
    dst.page_num_type = n.page_num_type;
    dst.picture_num = n.picture_num;
    dst.table_num = n.table_num;
    dst.equation_num = n.equation_num;
    dst.raw_ctrl_extra = n.raw_ctrl_extra.clone();
    dst.hide_header = n.hide_header;
    dst.hide_footer = n.hide_footer;
    dst.hide_master_page = n.hide_master_page;
    dst.hide_border = n.hide_border;
    dst.hide_fill = n.hide_fill;
    dst.first_page_border = n.first_page_border;
    dst.first_page_fill = n.first_page_fill;
    dst.hide_empty_line = n.hide_empty_line;
    let tolerance = dst.page_def.pagination_bottom_tolerance;
    dst.page_def = n.page_def.clone();
    dst.page_def.pagination_bottom_tolerance = tolerance;
    dst.page_border_fill = n.page_border_fill.clone();
    dst.extra_page_border_fills = n.extra_page_border_fills.clone();
}

/// 구역 머리 단 정의를 상태 값으로: 있으면 바꾸고, 없으면 문단 머리 정의 뒤에 넣고, null이면 뺀다.
fn put_col(sec: &mut Section, v: &Value) -> Result<(), String> {
    let head = head_column(&sec.paragraphs);
    let Some(p) = sec.paragraphs.first_mut() else {
        return Ok(());
    };
    if v.is_null() {
        if let Some(ci) = head {
            p.remove_control(ci);
        }
        return Ok(());
    }
    let cd = parse_column_def_ctrl(&bytes(&v["rec"])?);
    match head {
        Some(ci) => p.controls[ci] = Control::ColumnDef(cd),
        None => {
            let at = p
                .controls
                .iter()
                .take_while(|c| matches!(c, Control::SectionDef(_) | Control::ColumnDef(_)))
                .count();
            match p.insert_leading_definition(at, Control::ColumnDef(cd), &crate::storage::Unbounded) {
                Ok(()) => {}
                Err(never) => match never {},
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
