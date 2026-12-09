//! 표 밖 개체(그림·도형·수식·각주·머리말 등)를 레지스터 `o:<id>` 값으로.
//!
//! 값은 레코드 코덱(저장기·파서)으로 만든 바이트다(결정 2): 개체 하나를 빈 문단 하나에 넣어 쓴다.
//! 사이트마다 달라지는 것은 빼거나 열쇠로 바꾼다.
//! - 개체 안 문단 목록(글상자·캡션·머리말·각주 …)은 빈 문단 하나로 바꿔 쓴다(문단 모양 번호가 문서마다
//!   다르다). 그 글은 따로 스토리로 싣는다.
//! - 그림 자료 참조(bin 번호)는 `r` 목록의 차례(1부터)로 바꾸고 `r`에 내용 열쇠 `bin.<해시>`를 둔다.
//!   바이트는 한 번 쓰는 레지스터 `bin:<해시>`(`{ext, b}`).
//! - 각주·미주 번호는 문서 순서로 다시 매기는 값이라 0으로 둔다.

use base64::Engine as _;
use serde_json::{json, Value};

use craft_collab_ot::reg::RegOp;
use craft_collab_ot::text::Delta;
use std::collections::BTreeSet;

use super::formats::Keys;
use super::state::{HwpDoc, HwpOp};
use super::story::obj_kinds;
use crate::model::control::Control;
use crate::model::document::Document;
use crate::model::paragraph::Paragraph;
use crate::model::shape::{DrawingObjAttr, ShapeObject};
use crate::parser::body_text::parse_paragraph_list;
use crate::parser::record::Record;
use crate::serializer::body_text::serialize_paragraph_list;
use crate::serializer::record_writer::write_records;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

pub fn obj_key(id: u64) -> String {
    format!("o:{id}")
}

/// 그림 자료 열쇠 `bin.<해시>`의 바이트 레지스터.
pub fn bin_reg(key: &str) -> String {
    format!("bin:{}", key.trim_start_matches("bin."))
}

/// 개체 하나를 빈 문단 하나에 넣어 레코드 바이트로 쓴다(저장기와 같은 길).
pub fn encode(ctrl: &Control, data: Option<&[u8]>) -> Vec<u8> {
    let mut p = Paragraph::new_empty();
    p.insert_control_at(0, 0, ctrl.clone(), data.map(<[u8]>::to_vec));
    let mut records = Vec::new();
    serialize_paragraph_list(&[p], 0, &mut records);
    write_records(&records)
}

/// `encode`의 거꿀: (개체, CTRL_DATA).
pub fn decode(bytes: &[u8]) -> Result<(Control, Option<Vec<u8>>), String> {
    let records = Record::read_all(bytes).map_err(|e| format!("개체 레코드: {e:?}"))?;
    let mut paras = parse_paragraph_list(&records);
    let p = paras.first_mut().ok_or("개체 레코드에 문단이 없다")?;
    if p.controls.len() != 1 {
        return Err(format!("개체 레코드의 개체 수 {}", p.controls.len()));
    }
    let data = p.ctrl_data_records.first().cloned().flatten();
    let mut c = p.controls.remove(0);
    // 메모 본문은 필드 레코드가 아니라 구역의 메모 목록에 저장된다: 빈 본문 그릇을 둔다(본문은 그릇
    // 스토리로 따로 온다).
    if let Control::Field(f) = &mut c {
        if f.field_type == crate::model::control::FieldType::Memo && f.memo_paragraphs.is_empty() {
            f.memo_paragraphs.push(Paragraph::new_empty());
        }
    }
    Ok((c, data))
}

/// 개체 안 문단 그릇의 글 스토리 열쇠 `x:<개체 id>:<그릇 이름>`(이름은 [`containers`]).
pub fn inner_key(id: u64, name: &str) -> String {
    format!("x:{id}:{name}")
}

/// 개체 안 스토리 열쇠의 개체 id.
pub fn inner_owner(key: &str) -> Option<u64> {
    key.strip_prefix("x:")?.split(':').next()?.parse().ok()
}

/// 개체가 가진 문단 그릇들: (개체 안 자리 이름, 문단 목록). 이름: `tb` 글상자, `cap` 캡션(표·그림·도형),
/// `ocap` 차트·OLE 자체 캡션, `hf` 머리말·꼬리말, `fn` 각주·미주, `hc` 숨은 설명, `memo` 메모. 묶음 자식은
/// `g<i>.` 앞붙이. 표 칸은 표 모듈이 다룬다. 읽기용([`container_lists`])과 쓰기용을 한 정의로 만든다.
macro_rules! container_walk {
    ($top:ident, $shape:ident, $drawing:ident, $get_drawing:ident, $iter:ident $(, $m:tt)?) => {
        pub fn $top(c: &$($m)? Control) -> Vec<(String, &$($m)? Vec<Paragraph>)> {
            let mut out = Vec::new();
            match c {
                Control::Table(t) => {
                    if let Some(cap) = &$($m)? t.caption {
                        out.push(("cap".to_string(), &$($m)? cap.paragraphs));
                    }
                }
                Control::Picture(p) => {
                    if let Some(cap) = &$($m)? p.caption {
                        out.push(("cap".to_string(), &$($m)? cap.paragraphs));
                    }
                }
                Control::Shape(s) => $shape("", s, &mut out),
                Control::Header(h) => out.push(("hf".into(), &$($m)? h.paragraphs)),
                Control::Footer(h) => out.push(("hf".into(), &$($m)? h.paragraphs)),
                Control::Footnote(n) => out.push(("fn".into(), &$($m)? n.paragraphs)),
                Control::Endnote(n) => out.push(("fn".into(), &$($m)? n.paragraphs)),
                Control::HiddenComment(h) => out.push(("hc".into(), &$($m)? h.paragraphs)),
                Control::Field(f) if !f.memo_paragraphs.is_empty() => {
                    out.push(("memo".into(), &$($m)? f.memo_paragraphs))
                }
                _ => {}
            }
            out
        }

        fn $drawing<'a>(
            at: &str,
            d: &'a $($m)? DrawingObjAttr,
            out: &mut Vec<(String, &'a $($m)? Vec<Paragraph>)>,
        ) {
            if let Some(tb) = &$($m)? d.text_box {
                out.push((format!("{at}tb"), &$($m)? tb.paragraphs));
            }
            if let Some(cap) = &$($m)? d.caption {
                out.push((format!("{at}cap"), &$($m)? cap.paragraphs));
            }
        }

        fn $shape<'a>(
            at: &str,
            s: &'a $($m)? ShapeObject,
            out: &mut Vec<(String, &'a $($m)? Vec<Paragraph>)>,
        ) {
            match s {
                ShapeObject::Picture(p) => {
                    if let Some(cap) = &$($m)? p.caption {
                        out.push((format!("{at}cap"), &$($m)? cap.paragraphs));
                    }
                }
                ShapeObject::Group(g) => {
                    for (i, child) in g.children.$iter().enumerate() {
                        $shape(&format!("{at}g{i}."), child, out);
                    }
                    if let Some(cap) = &$($m)? g.caption {
                        out.push((format!("{at}cap"), &$($m)? cap.paragraphs));
                    }
                }
                ShapeObject::Chart(c) => {
                    $drawing(at, &$($m)? c.drawing, out);
                    if let Some(cap) = &$($m)? c.caption {
                        out.push((format!("{at}ocap"), &$($m)? cap.paragraphs));
                    }
                }
                ShapeObject::Ole(o) => {
                    $drawing(at, &$($m)? o.drawing, out);
                    if let Some(cap) = &$($m)? o.caption {
                        out.push((format!("{at}ocap"), &$($m)? cap.paragraphs));
                    }
                }
                s => {
                    if let Some(d) = s.$get_drawing() {
                        $drawing(at, d, out);
                    }
                }
            }
        }
    };
}

container_walk!(containers, shape_containers, drawing_containers, drawing_mut, iter_mut, mut);
container_walk!(container_lists, shape_lists, drawing_lists, drawing, iter);

/// 개체 바로 안(문단 그릇 밖)의 그림 자료 참조를 차례대로 돈다.
fn bin_refs(c: &mut Control, f: &mut dyn FnMut(&mut u16)) {
    fn drawing(d: &mut DrawingObjAttr, f: &mut dyn FnMut(&mut u16)) {
        if let Some(img) = d.fill.image.as_mut() {
            f(&mut img.bin_data_id);
        }
    }
    fn shape(s: &mut ShapeObject, f: &mut dyn FnMut(&mut u16)) {
        match s {
            ShapeObject::Picture(p) => f(&mut p.image_attr.bin_data_id),
            ShapeObject::Group(g) => g.children.iter_mut().for_each(|c| shape(c, f)),
            ShapeObject::Ole(o) => {
                drawing(&mut o.drawing, f);
                // u16 밖의 참조는 번호 뜻이 아니다(`prune_unreferenced_bin_data`와 같게).
                if let Ok(mut id) = u16::try_from(o.bin_data_id) {
                    f(&mut id);
                    o.bin_data_id = u32::from(id);
                }
            }
            s => {
                if let Some(d) = s.drawing_mut() {
                    drawing(d, f);
                }
            }
        }
    }
    match c {
        Control::Picture(p) => f(&mut p.image_attr.bin_data_id),
        Control::Shape(s) => shape(s, f),
        _ => {}
    }
}

/// 사이트마다 달라지는 것을 뺀 개체(문단 그릇은 빈 문단 하나, 각주 번호 0).
fn canonical(c: &Control) -> Control {
    let mut c = c.clone();
    for (_, paras) in containers(&mut c) {
        if !paras.is_empty() {
            *paras = vec![Paragraph::new_empty()];
        }
    }
    match &mut c {
        Control::Footnote(n) => n.number = 0,
        Control::Endnote(n) => n.number = 0,
        // 자동 번호(각주·미주·캡션·쪽 번호)의 번호는 문서 차례로 매기는 값이다: 받은 뒤 다시 매긴다
        // (`assign_auto_numbers`, 각주·미주는 `refresh_footnote_numbers`·`refresh_endnote_numbers`).
        Control::AutoNumber(a) => {
            a.number = 0;
            a.assigned_number = 0;
        }
        // 레코드 밖(rhwp 보조 스트림)에 저장되고 글자 편집을 따라가는 값: 스토리 글자 속성 `lf`로 싣는다.
        Control::Field(f) => f.hyperlink_format = None,
        _ => {}
    }
    c
}

/// 개체의 레지스터 값과 그것이 쓰는 그림 자료(열쇠, 이 문서 번호).
pub fn obj_value(c: &Control, data: Option<&[u8]>, keys: &Keys) -> (Value, Vec<(String, u16)>) {
    let mut c = canonical(c);
    let mut r: Vec<Value> = Vec::new();
    let mut bins = Vec::new();
    bin_refs(&mut c, &mut |id| {
        if *id == 0 {
            return;
        }
        let k = keys.bin_ref(*id);
        let at = match r.iter().position(|x| *x == k) {
            Some(i) => i,
            None => {
                if let Some(s) = k.as_str() {
                    bins.push((s.to_string(), *id));
                }
                r.push(k);
                r.len() - 1
            }
        };
        *id = at as u16 + 1;
    });
    (json!({ "b": B64.encode(encode(&c, data)), "r": r }), bins)
}

/// 값이 쓰는 그림 자료 열쇠들.
pub fn value_bins(v: &Value) -> Vec<String> {
    v.get("r")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect()
}

/// 그림 자료 바이트 레지스터 값.
pub fn bin_value(keys: &Keys, id: u16) -> Option<Value> {
    let (ext, bytes) = keys.bin_payload(id)?;
    Some(json!({ "ext": ext, "b": B64.encode(bytes) }))
}

/// 레지스터 값으로 개체를 만든다(그림 자료는 이미 문서에 있어야 한다: `ensure_bin`).
pub fn from_value(v: &Value, keys: &Keys) -> Result<(Control, Option<Vec<u8>>), String> {
    let b = v.get("b").and_then(Value::as_str).ok_or("개체 값에 b가 없다")?;
    let bytes = B64.decode(b).map_err(|e| format!("개체 값: {e}"))?;
    let (mut c, data) = decode(&bytes)?;
    let r = v.get("r").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut err = None;
    bin_refs(&mut c, &mut |id| {
        if *id == 0 {
            return;
        }
        match r.get(*id as usize - 1) {
            Some(Value::String(k)) => match keys.find_bin(k) {
                Some(local) => *id = local,
                None => err = Some(format!("그림 자료 {k}가 없다")),
            },
            Some(Value::Number(n)) => *id = n.as_u64().unwrap_or(0) as u16,
            _ => err = Some(format!("개체 값의 그림 참조 {id}가 r에 없다")),
        }
    });
    match err {
        Some(e) => Err(e),
        None => Ok((c, data)),
    }
}

/// 그림 자료 열쇠가 문서에 없으면 상태의 바이트로 붙인다.
pub fn ensure_bin(
    doc: &mut Document,
    reg: &craft_collab_ot::reg::RegDoc,
    key: &str,
) -> Result<(), String> {
    if Keys::new(doc).find_bin(key).is_some() {
        return Ok(());
    }
    let v = reg
        .0
        .get(&bin_reg(key))
        .ok_or_else(|| format!("그림 자료 {key}의 바이트가 상태에 없다"))?;
    let ext = v.get("ext").and_then(Value::as_str).unwrap_or("");
    let b = v.get("b").and_then(Value::as_str).ok_or("그림 자료 값에 b가 없다")?;
    let bytes = B64.decode(b).map_err(|e| format!("그림 자료 {key}: {e}"))?;
    crate::model::bin_data::register_embedded_bin_data(doc, bytes, ext);
    if Keys::new(doc).find_bin(key).is_none() {
        return Err(format!("그림 자료 {key}를 붙였는데 찾지 못한다"));
    }
    Ok(())
}

/// 받은 값으로 만든 새 개체 `new`에 옛 개체의 문단 그릇(같은 자리 이름)·각주 번호·링크 서식을 옮긴다.
/// 옛 개체에 없던 그릇(새 캡션 등)의 이름을 돌려준다: 그 글은 상태 스토리로 채워야 한다.
pub fn keep_inner(old: &mut Control, new: &mut Control) -> Vec<String> {
    let number = match old {
        Control::Footnote(n) => Some(n.number),
        Control::Endnote(n) => Some(n.number),
        _ => None,
    };
    let mut olds: Vec<(String, &mut Vec<Paragraph>)> = containers(old);
    let mut added = Vec::new();
    for (name, paras) in containers(new) {
        match olds.iter_mut().find(|(n, _)| *n == name) {
            Some((_, o)) => std::mem::swap(paras, *o),
            None => added.push(name),
        }
    }
    match (new, number) {
        (Control::Footnote(n), Some(k)) => n.number = k,
        (Control::Endnote(n), Some(k)) => n.number = k,
        (Control::Field(n), _) => {
            if let Control::Field(o) = old {
                n.hyperlink_format = o.hyperlink_format.take();
            }
        }
        _ => {}
    }
    added
}

/// 상태의 개체 `id`(레지스터 `o:<id>`)로 새 개체를 만든다.
pub fn make(st: &HwpDoc, id: u64, keys: &Keys) -> Result<(Control, Option<Vec<u8>>), String> {
    let v = st
        .reg
        .0
        .get(&obj_key(id))
        .ok_or_else(|| format!("개체 {id}의 값이 상태에 없다"))?;
    from_value(v, keys)
}

/// 스토리의 표 밖 개체가 쓰는 그림 자료 열쇠를 `out`에 더한다.
pub fn story_bins(st: &HwpDoc, story: &Delta, out: &mut BTreeSet<String>) {
    for (id, kind) in obj_kinds(story) {
        if kind != "tbl" {
            if let Some(v) = st.reg.0.get(&obj_key(id)) {
                out.extend(value_bins(v));
            }
        }
    }
}

/// 문서 개체가 상태 값과 다르면 set을 `out`에 낸다(쓰는 그림 자료 바이트가 상태에 없으면 그것 먼저).
pub fn capture_object(
    st: &HwpDoc,
    c: &Control,
    data: Option<&[u8]>,
    id: u64,
    keys: &Keys,
    out: &mut Vec<HwpOp>,
) {
    let (v, bins) = obj_value(c, data, keys);
    let key = obj_key(id);
    if st.reg.0.get(&key) == Some(&v) {
        return;
    }
    for (k, bid) in bins {
        let rk = bin_reg(&k);
        let sent = out
            .iter()
            .any(|op| matches!(op, HwpOp::Reg(r) if r.key == rk));
        if !sent && !st.reg.0.contains_key(&rk) {
            if let Some(b) = bin_value(keys, bid) {
                out.push(HwpOp::Reg(RegOp::set(rk, b)));
            }
        }
    }
    out.push(HwpOp::Reg(RegOp::set(key, v)));
}

#[cfg(test)]
pub(crate) mod tests;
