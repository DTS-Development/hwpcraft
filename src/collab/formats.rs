//! 서식표(DocInfo) 내용 열쇠 (설계 결정 1·2, 12-08).
//!
//! 글자·문단 모양 등은 문서마다 번호가 다르다(두 사람이 동시에 새 모양을 만들면 같은 번호에 다른 모양).
//! 그래서 상태와 op에는 번호 대신 **내용 열쇠**를 싣는다.
//!
//! - 값: 항목의 serde 값에서 `raw_data`를 빼고, 다른 표를 가리키는 번호(글꼴·테두리/배경·탭·번호·
//!   글머리표·글자 모양·bin)를 그 항목의 열쇠로 바꾼 것. 0(없음)은 `null`, 표 밖 번호는 숫자 그대로.
//! - 열쇠: `<종류>.<값의 blake3 앞 32자>`. 상태 레지스터 `k:<열쇠>`에 값을 둔다(한 번 쓰면 같은 값만
//!   다시 쓰이니 충돌이 없다. 되돌리기에서도 지우지 않는다).
//! - 스타일은 이름이 정체: 문단 속성 `st`는 이름, 정의는 레지스터 `sty:<이름>`(마지막 쓰기가 이긴다).
//! - 받는 쪽은 값을 풀어 같은 값이 있으면 그 번호를, 없으면 뒤에 붙인다(`intern`). 참가자마다 번호는
//!   달라도 내용은 같다.
//!
//! HWP 레코드 코덱은 HWPX 전용 필드(글자 칠·`break_latin_word`·`lock_form`·글머리 원본 XML 등)를
//! 잃는다(왕복 시험으로 확인). 결정 2의 단서대로 잃는 형에 `Deserialize`를 더해 serde 값으로 오간다.

use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::HashMap;

use super::story::Formats;
use crate::model::bin_data::{BinDataBytes, BinDataContent, BinDataResolver};
use crate::model::document::{DocInfo, Document};
use crate::model::style::{
    BorderFill, Bullet, CharShape, Font, HeadType, Numbering, ParaShape, Style, TabDef,
};

/// 서식 열쇠 레지스터 접두.
pub const K_PREFIX: &str = "k:";
/// 스타일 레지스터 접두.
pub const STY_PREFIX: &str = "sty:";

/// 내용 열쇠를 다는 표.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tbl {
    /// 언어 슬롯별 글꼴(열쇠는 슬롯과 무관).
    Font(usize),
    Border,
    Tab,
    Char,
    Numbering,
    Bullet,
    Para,
}

impl Tbl {
    fn prefix(self) -> &'static str {
        match self {
            Tbl::Font(_) => "fo",
            Tbl::Border => "bf",
            Tbl::Tab => "tb",
            Tbl::Char => "cs",
            Tbl::Numbering => "nb",
            Tbl::Bullet => "bu",
            Tbl::Para => "ps",
        }
    }

    fn len(self, info: &DocInfo) -> usize {
        match self {
            Tbl::Font(s) => info.font_faces.get(s).map_or(0, Vec::len),
            Tbl::Border => info.border_fills.len(),
            Tbl::Tab => info.tab_defs.len(),
            Tbl::Char => info.char_shapes.len(),
            Tbl::Numbering => info.numberings.len(),
            Tbl::Bullet => info.bullets.len(),
            Tbl::Para => info.para_shapes.len(),
        }
    }
}

/// 열쇠의 종류(접두)로 표를 고른다. 글꼴은 슬롯을 부른 쪽이 준다.
fn tbl_of(key: &str, slot: usize) -> Option<Tbl> {
    Some(match key.split('.').next()? {
        "fo" => Tbl::Font(slot),
        "bf" => Tbl::Border,
        "tb" => Tbl::Tab,
        "cs" => Tbl::Char,
        "nb" => Tbl::Numbering,
        "bu" => Tbl::Bullet,
        "ps" => Tbl::Para,
        _ => return None,
    })
}

/// `key`(`<종류>.<해시>`)가 값 `v`의 서식 열쇠인가(받은 서식 내용 검사).
pub fn format_key_of(key: &str, v: &Value) -> bool {
    key.split_once('.').is_some_and(|(kind, _)| hash_key(kind, v) == key)
}

fn hash_key(prefix: &str, v: &Value) -> String {
    let h = blake3::hash(v.to_string().as_bytes()).to_hex();
    format!("{prefix}.{}", &h[..32])
}

fn ser<T: serde::Serialize>(item: &T) -> Map<String, Value> {
    match serde_json::to_value(item) {
        Ok(Value::Object(mut m)) => {
            m.remove("raw_data");
            m
        }
        // 모델 형은 모두 구조체라 여기 오지 않는다.
        _ => Map::new(),
    }
}

thread_local! {
    /// 지연 그림 바이트의 해시 열쇠: (리졸버 주소, 항목 키, 확장자) -> (리졸버 약한 참조, 열쇠). `Keys`는 잡을
    /// 때마다 새로 만들므로, 그림 바이트 전체를 풀고 해시하는 일을 여기서 한 번만 한다. 약한 참조는 리졸버
    /// 할당을 놓지 않아 주소가 다른 리졸버에 다시 쓰이지 않는다(내용은 놓으므로 컨테이너를 붙잡지 않는다).
    static BIN_HASH: RefCell<HashMap<(usize, String, String), (std::sync::Weak<dyn BinDataResolver>, Value)>> =
        RefCell::new(HashMap::new());
}

/// 그림 자료 하나의 바이트 해시 열쇠(`bin.<확장자+바이트 blake3 앞 32자>`).
fn bin_hash(c: &BinDataContent) -> Value {
    let hash = |data: &[u8]| {
        let mut h = blake3::Hasher::new();
        h.update(c.extension.as_bytes());
        h.update(&[0]);
        h.update(data);
        json!(format!("bin.{}", &h.finalize().to_hex()[..32]))
    };
    let (resolver, key) = match &c.data {
        // 이미 메모리에 있는 바이트는 복사하지 않고 해시한다.
        BinDataBytes::Loaded(v) => return hash(v),
        BinDataBytes::Lazy { resolver, key } => (resolver, key),
    };
    let id = (std::sync::Arc::as_ptr(resolver) as *const () as usize, key.clone(), c.extension.clone());
    let hit = BIN_HASH.with(|m| {
        m.borrow()
            .get(&id)
            .filter(|(w, _)| w.upgrade().is_some_and(|r| std::sync::Arc::ptr_eq(&r, resolver)))
            .map(|(_, v)| v.clone())
    });
    if let Some(v) = hit {
        return v;
    }
    let v = hash(&c.data.load_shared());
    BIN_HASH.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() >= 4096 {
            m.retain(|_, (w, _)| w.strong_count() > 0);
        }
        m.insert(id, (std::sync::Arc::downgrade(resolver), v.clone()));
    });
    v
}

#[cfg(test)]
thread_local! {
    /// 열쇠 -> 번호 표를 만든 횟수(시험용).
    pub(crate) static REV_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 문서 서식표의 번호 <-> 열쇠. 만든 뒤 서식표가 바뀌면 새로 만든다(번호 기준 기억을 오래 들고 있지 않는다).
pub struct Keys<'a> {
    info: &'a DocInfo,
    bins: &'a [BinDataContent],
    memo: RefCell<KeyMemo>,
}

/// [`Keys`]가 번호 <-> 열쇠를 셈한 기억. 서식표·그림 자료가 그대로인 동안만 다른 [`Keys`]에 넘겨 쓴다
/// ([`Keys::with_memo`]).
#[derive(Default)]
pub(crate) struct KeyMemo {
    fwd: HashMap<(Tbl, usize), (String, Value)>,
    rev: HashMap<Tbl, HashMap<String, usize>>,
    bins: HashMap<u16, Value>,
    styles: Option<Vec<String>>,
}

impl<'a> Keys<'a> {
    pub fn new(doc: &'a Document) -> Self {
        Self::of(&doc.doc_info, &doc.bin_data_content)
    }

    pub fn of(info: &'a DocInfo, bins: &'a [BinDataContent]) -> Self {
        Self::with_memo(info, bins, KeyMemo::default())
    }

    /// 앞서 같은 서식표·그림 자료로 셈한 기억을 이어 쓴다. 그 뒤에 서식표나 그림 자료가 바뀌었으면 빈 기억을 줘야 한다.
    pub(crate) fn with_memo(info: &'a DocInfo, bins: &'a [BinDataContent], memo: KeyMemo) -> Self {
        Keys {
            info,
            bins,
            memo: RefCell::new(memo),
        }
    }

    /// 셈한 기억을 꺼낸다([`Self::with_memo`]로 이어 쓴다).
    pub(crate) fn into_memo(self) -> KeyMemo {
        self.memo.into_inner()
    }

    /// bin 참조(1부터, 0 = 없음) -> 바이트 해시 열쇠(내용이 없는 참조는 번호 그대로).
    pub(crate) fn bin_ref(&self, id: u16) -> Value {
        if id == 0 {
            return Value::Null;
        }
        if let Some(v) = self.memo.borrow().bins.get(&id) {
            return v.clone();
        }
        let v = match crate::model::bin_data::content_index(self.bins, id) {
            Some(i) => bin_hash(&self.bins[i]),
            None => json!(id),
        };
        self.memo.borrow_mut().bins.insert(id, v.clone());
        v
    }

    /// bin 열쇠의 이 문서 참조 번호(1부터).
    pub(crate) fn find_bin(&self, key: &str) -> Option<u16> {
        (1..=self.bins.len().max(self.info.bin_data_list.len()))
            .filter_map(|i| u16::try_from(i).ok())
            .find(|&id| self.bin_ref(id).as_str() == Some(key))
    }

    /// bin 참조의 (확장자, 바이트).
    pub(crate) fn bin_payload(&self, id: u16) -> Option<(String, Vec<u8>)> {
        let c = &self.bins[crate::model::bin_data::content_index(self.bins, id)?];
        Some((c.extension.clone(), c.data.load_shared().to_vec()))
    }

    /// 0부터 세는 참조.
    fn ref0(&self, t: Tbl, id: usize) -> Value {
        match self.key(t, id) {
            Some(k) => json!(k),
            None => json!(id),
        }
    }

    /// 1부터 세는 참조(0 = 없음).
    pub(crate) fn ref1(&self, t: Tbl, id: u16) -> Value {
        if id == 0 {
            return Value::Null;
        }
        match self.key(t, id as usize - 1) {
            Some(k) => json!(k),
            None => json!(id),
        }
    }

    /// `t` 표 `idx` 항목의 열쇠(표 밖이면 `None`).
    pub fn key(&self, t: Tbl, idx: usize) -> Option<String> {
        self.entry(t, idx).map(|(k, _)| k)
    }

    /// 열쇠와 값.
    pub fn entry(&self, t: Tbl, idx: usize) -> Option<(String, Value)> {
        if idx >= t.len(self.info) {
            return None;
        }
        if let Some(e) = self.memo.borrow().fwd.get(&(t, idx)) {
            return Some(e.clone());
        }
        let v = Value::Object(self.value(t, idx));
        let e = (hash_key(t.prefix(), &v), v);
        self.memo.borrow_mut().fwd.insert((t, idx), e.clone());
        Some(e)
    }

    fn value(&self, t: Tbl, idx: usize) -> Map<String, Value> {
        let info = self.info;
        match t {
            Tbl::Font(s) => {
                let f = &info.font_faces[s][idx];
                let mut m = ser(f);
                if let Some(b) = f.resolved_bin_data_id {
                    m.insert("resolved_bin_data_id".into(), self.bin_ref(b));
                }
                if let (Some(sub), Some(Value::Object(sm))) =
                    (&f.subst_font, m.get_mut("subst_font"))
                {
                    if let Some(b) = sub.resolved_bin_data_id {
                        sm.insert("resolved_bin_data_id".into(), self.bin_ref(b));
                    }
                }
                // serde가 건너뛰는 필드(HWP3 원본 조판 출처)도 내용이다.
                if let Some(p) = f.native_program {
                    m.insert("native_program".into(), json!(p));
                }
                m
            }
            Tbl::Border => {
                let b = &info.border_fills[idx];
                let mut m = ser(b);
                if let (Some(img), Some(Value::Object(fill))) = (&b.fill.image, m.get_mut("fill")) {
                    if let Some(Value::Object(im)) = fill.get_mut("image") {
                        im.insert("bin_data_id".into(), self.bin_ref(img.bin_data_id));
                    }
                }
                m
            }
            Tbl::Tab => ser(&info.tab_defs[idx]),
            Tbl::Char => {
                let c = &info.char_shapes[idx];
                let mut m = ser(c);
                // 속성 비트는 저장할 때 모델 필드로 다시 짠다(편집 명령은 비트를 고치지 않는다).
                // 저장했다 다시 연 문서와 열쇠가 같도록 레코드 왕복 값으로 맞춘다.
                let rec = crate::serializer::char_shape::serialize_char_shape(c);
                if let Ok(y) = crate::parser::doc_info::parse_char_shape(&rec) {
                    m.insert("attr".into(), json!(y.attr));
                }
                let fonts: Vec<Value> = c
                    .font_ids
                    .iter()
                    .enumerate()
                    .map(|(s, &f)| self.ref0(Tbl::Font(s), f as usize))
                    .collect();
                m.insert("font_ids".into(), Value::Array(fonts));
                m.insert(
                    "border_fill_id".into(),
                    self.ref1(Tbl::Border, c.border_fill_id),
                );
                m
            }
            Tbl::Numbering => {
                let n = &info.numberings[idx];
                let mut m = ser(n);
                if let Some(Value::Array(heads)) = m.get_mut("heads") {
                    for (h, src) in heads.iter_mut().zip(n.heads.iter()) {
                        h["char_shape_id"] = self.ref0(Tbl::Char, src.char_shape_id as usize);
                    }
                }
                m
            }
            Tbl::Bullet => {
                let b = &info.bullets[idx];
                let mut m = ser(b);
                m.insert(
                    "char_shape_id".into(),
                    self.ref0(Tbl::Char, b.char_shape_id as usize),
                );
                // serde가 건너뛰는 HWPX 원본 표지.
                m.insert(
                    "hwpx_image_without_ref".into(),
                    json!(b.hwpx_image_without_ref),
                );
                m
            }
            Tbl::Para => {
                let p = &info.para_shapes[idx];
                let mut m = ser(p);
                // 글자 모양과 같은 까닭으로 저장 때 다시 짜는 필드(속성 비트·5.0.2.5 줄간격).
                let rec = crate::serializer::doc_info::serialize_para_shape(p);
                if let Ok(y) = crate::parser::doc_info::parse_para_shape(&rec) {
                    m.insert("attr1".into(), json!(y.attr1));
                    m.insert("attr3".into(), json!(y.attr3));
                    m.insert("line_spacing_v2".into(), json!(y.line_spacing_v2));
                }
                m.insert(
                    "tab_def_id".into(),
                    self.ref0(Tbl::Tab, p.tab_def_id as usize),
                );
                let head = if p.head_type == HeadType::Bullet {
                    Tbl::Bullet
                } else {
                    Tbl::Numbering
                };
                m.insert("numbering_id".into(), self.ref1(head, p.numbering_id));
                m.insert(
                    "border_fill_id".into(),
                    self.ref1(Tbl::Border, p.border_fill_id),
                );
                m
            }
        }
    }

    /// 이 문서에서 열쇠 `key`의 번호.
    pub fn find(&self, t: Tbl, key: &str) -> Option<usize> {
        if !self.memo.borrow().rev.contains_key(&t) {
            #[cfg(test)]
            REV_BUILDS.with(|n| n.set(n.get() + 1));
            let mut index = HashMap::new();
            for i in 0..t.len(self.info) {
                if let Some(k) = self.key(t, i) {
                    // 같은 값이 여럿이면 앞 번호.
                    index.entry(k).or_insert(i);
                }
            }
            self.memo.borrow_mut().rev.insert(t, index);
        }
        self.memo.borrow().rev[&t].get(key).copied()
    }

    /// 열쇠의 값(글꼴은 어느 슬롯에서든).
    pub fn lookup(&self, key: &str) -> Option<Value> {
        if key.starts_with("fo.") {
            return (0..self.info.font_faces.len()).find_map(|s| {
                self.find(Tbl::Font(s), key)
                    .and_then(|i| self.entry(Tbl::Font(s), i))
                    .map(|(_, v)| v)
            });
        }
        let t = tbl_of(key, 0)?;
        self.find(t, key)
            .and_then(|i| self.entry(t, i))
            .map(|(_, v)| v)
    }

    /// 스타일 이름(문서 순서). 같은 이름이 또 나오면 `이름#2`, `이름#3`…
    pub fn style_names(&self) -> Vec<String> {
        if let Some(n) = &self.memo.borrow().styles {
            return n.clone();
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let names: Vec<String> = self
            .info
            .styles
            .iter()
            .map(|s| {
                let n = seen.entry(&s.local_name).or_insert(0);
                *n += 1;
                if *n == 1 {
                    s.local_name.clone()
                } else {
                    format!("{}#{}", s.local_name, n)
                }
            })
            .collect();
        self.memo.borrow_mut().styles = Some(names.clone());
        names
    }

    /// 스타일 정의 값(문단·글자 모양은 열쇠, 다음 스타일은 이름).
    pub fn style_value(&self, idx: usize) -> Value {
        let s = &self.info.styles[idx];
        let mut m = ser(s);
        m.insert(
            "para_shape_id".into(),
            self.ref0(Tbl::Para, s.para_shape_id as usize),
        );
        m.insert(
            "char_shape_id".into(),
            self.ref0(Tbl::Char, s.char_shape_id as usize),
        );
        let names = self.style_names();
        m.insert(
            "next_style_id".into(),
            names
                .get(s.next_style_id as usize)
                .map_or(json!(s.next_style_id), |n| json!(n)),
        );
        Value::Object(m)
    }
}

impl Formats for Keys<'_> {
    fn char_shape(&self, id: u32) -> Value {
        self.ref0(Tbl::Char, id as usize)
    }
    fn para_shape(&self, id: u16) -> Value {
        self.ref0(Tbl::Para, id as usize)
    }
    fn style(&self, id: u8) -> Value {
        self.style_names()
            .get(id as usize)
            .map_or(json!(id), |n| json!(n))
    }
    fn char_shape_id(&self, v: &Value) -> Option<u32> {
        match v {
            Value::String(k) => self.find(Tbl::Char, k).and_then(|i| u32::try_from(i).ok()),
            _ => v.as_u64().and_then(|n| u32::try_from(n).ok()),
        }
    }
    fn para_shape_id(&self, v: &Value) -> Option<u16> {
        match v {
            Value::String(k) => self.find(Tbl::Para, k).and_then(|i| u16::try_from(i).ok()),
            _ => v.as_u64().and_then(|n| u16::try_from(n).ok()),
        }
    }
    fn style_id(&self, v: &Value) -> Option<u8> {
        match v {
            Value::String(n) => self
                .style_names()
                .iter()
                .position(|x| x == n)
                .and_then(|i| u8::try_from(i).ok()),
            _ => v.as_u64().and_then(|n| u8::try_from(n).ok()),
        }
    }
}

// ───────────────────────────── 상태에 열쇠 싣기 ─────────────────────────────

/// 값 안의 하위 열쇠(문자열 참조)를 (열쇠, 글꼴 슬롯)으로.
fn sub_keys(v: &Value) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let s = |x: &Value| x.as_str().map(str::to_string);
    if let Some(Value::Array(f)) = v.get("font_ids") {
        for (slot, x) in f.iter().enumerate() {
            out.extend(s(x).map(|k| (k, slot)));
        }
    }
    for name in [
        "border_fill_id",
        "tab_def_id",
        "numbering_id",
        "char_shape_id",
        "para_shape_id",
    ] {
        if let Some(k) = v.get(name).and_then(|x| s(x)) {
            out.push((k, 0));
        }
    }
    if let Some(Value::Array(heads)) = v.get("heads") {
        for h in heads {
            out.extend(h.get("char_shape_id").and_then(|x| s(x)).map(|k| (k, 0)));
        }
    }
    // bin 열쇠는 레지스터가 아니다(바이트 전송은 개체 단계).
    out.retain(|(k, _)| !k.starts_with("bin."));
    out
}

/// 열쇠 `key`(와 그 하위 열쇠)가 상태에 없으면 `k:` 레지스터 set을 하위부터 `out`에 쌓는다.
pub fn ensure_key(
    reg: &craft_collab_ot::reg::RegDoc,
    keys: &Keys,
    key: &str,
    out: &mut Vec<(String, Value)>,
) -> Result<(), String> {
    let rk = format!("{K_PREFIX}{key}");
    if reg.0.contains_key(&rk) || out.iter().any(|(k, _)| *k == rk) {
        return Ok(());
    }
    let v = keys
        .lookup(key)
        .ok_or_else(|| format!("서식 열쇠 {key}가 문서에 없다"))?;
    for (sub, _) in sub_keys(&v) {
        ensure_key(reg, keys, &sub, out)?;
    }
    out.push((rk, v));
    Ok(())
}

// ───────────────────────────── 받은 열쇠를 문서에 넣기 ─────────────────────────────

/// 상태의 값으로 열쇠 `key`를 문서 서식표에 찾거나 붙인다. 붙였으면 `added`를 켠다.
pub fn intern(
    doc: &mut Document,
    reg: &craft_collab_ot::reg::RegDoc,
    key: &str,
    slot: usize,
    added: &mut bool,
) -> Result<usize, String> {
    let t = tbl_of(key, slot).ok_or_else(|| format!("모르는 서식 열쇠 {key}"))?;
    if let Some(i) = Keys::new(doc).find(t, key) {
        return Ok(i);
    }
    let mut v = reg
        .0
        .get(&format!("{K_PREFIX}{key}"))
        .cloned()
        .ok_or_else(|| format!("서식 열쇠 {key}의 값이 상태에 없다"))?;
    // 하위 참조를 이 문서 번호로.
    let mut sub = |x: &mut Value, t1: bool, slot: usize, added: &mut bool| -> Result<(), String> {
        match x {
            Value::String(k) if k.starts_with("bin.") => {
                let k = k.clone();
                let id = find_bin(doc, &k).ok_or_else(|| format!("그림 자료 {k}가 없다"))?;
                *x = json!(id);
            }
            Value::String(k) => {
                let k = k.clone();
                let i = intern(doc, reg, &k, slot, added)?;
                *x = json!(if t1 { i + 1 } else { i });
            }
            Value::Null => *x = json!(0),
            _ => {}
        }
        Ok(())
    };
    let o = v.as_object_mut().ok_or("서식 값이 객체가 아니다")?;
    let de = |e: serde_json::Error| format!("서식 값 {key}: {e}");
    let idx;
    match t {
        Tbl::Font(s) => {
            let native = o
                .remove("native_program")
                .map(serde_json::from_value)
                .transpose()
                .map_err(de)?;
            if let Some(b) = o.get_mut("resolved_bin_data_id") {
                if !b.is_null() {
                    sub(b, false, 0, added)?;
                }
            }
            if let Some(Value::Object(sm)) = o.get_mut("subst_font") {
                if let Some(b) = sm.get_mut("resolved_bin_data_id") {
                    if !b.is_null() {
                        sub(b, false, 0, added)?;
                    }
                }
            }
            let mut f: Font = serde_json::from_value(v).map_err(de)?;
            f.native_program = native;
            while doc.doc_info.font_faces.len() <= s {
                doc.doc_info.font_faces.push(Vec::new());
            }
            idx = doc.doc_info.font_faces[s].len();
            doc.doc_info.font_faces[s].push(f);
        }
        Tbl::Border => {
            if let Some(b) = o
                .get_mut("fill")
                .and_then(|f| f.get_mut("image"))
                .and_then(|i| i.get_mut("bin_data_id"))
            {
                sub(b, false, 0, added)?;
            }
            let b: BorderFill = serde_json::from_value(v).map_err(de)?;
            idx = doc.doc_info.border_fills.len();
            doc.doc_info.border_fills.push(b);
        }
        Tbl::Tab => {
            let td: TabDef = serde_json::from_value(v).map_err(de)?;
            idx = doc.doc_info.tab_defs.len();
            doc.doc_info.tab_defs.push(td);
        }
        Tbl::Char => {
            if let Some(Value::Array(f)) = o.get_mut("font_ids") {
                for (s, x) in f.iter_mut().enumerate() {
                    sub(x, false, s, added)?;
                }
            }
            if let Some(b) = o.get_mut("border_fill_id") {
                sub(b, true, 0, added)?;
            }
            let c: CharShape = serde_json::from_value(v).map_err(de)?;
            idx = doc.doc_info.char_shapes.len();
            doc.doc_info.char_shapes.push(c);
        }
        Tbl::Numbering => {
            if let Some(Value::Array(heads)) = o.get_mut("heads") {
                for h in heads {
                    if let Some(x) = h.get_mut("char_shape_id") {
                        sub(x, false, 0, added)?;
                    }
                }
            }
            let n: Numbering = serde_json::from_value(v).map_err(de)?;
            idx = doc.doc_info.numberings.len();
            doc.doc_info.numberings.push(n);
        }
        Tbl::Bullet => {
            let without = o
                .remove("hwpx_image_without_ref")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            if let Some(x) = o.get_mut("char_shape_id") {
                sub(x, false, 0, added)?;
            }
            let mut b: Bullet = serde_json::from_value(v).map_err(de)?;
            b.hwpx_image_without_ref = without;
            idx = doc.doc_info.bullets.len();
            doc.doc_info.bullets.push(b);
            doc.doc_info.bullet_count = doc.doc_info.bullets.len() as u32;
        }
        Tbl::Para => {
            if let Some(x) = o.get_mut("tab_def_id") {
                sub(x, false, 0, added)?;
            }
            if let Some(x) = o.get_mut("numbering_id") {
                sub(x, true, 0, added)?;
            }
            if let Some(x) = o.get_mut("border_fill_id") {
                sub(x, true, 0, added)?;
            }
            let p: ParaShape = serde_json::from_value(v).map_err(de)?;
            idx = doc.doc_info.para_shapes.len();
            doc.doc_info.para_shapes.push(p);
        }
    }
    *added = true;
    doc.doc_info.raw_stream_dirty = true;
    Ok(idx)
}

/// bin 열쇠의 이 문서 참조 번호(1부터).
fn find_bin(doc: &Document, key: &str) -> Option<u16> {
    Keys::new(doc).find_bin(key)
}

/// 상태의 스타일 정의(`sty:<이름>`)를 문서 스타일 표에 맞춘다(있으면 고치고 없으면 붙인다).
/// 다음 스타일은 이름으로 다시 잇는다. 무엇이든 바꿨으면 `true`.
pub fn sync_styles(doc: &mut Document, reg: &craft_collab_ot::reg::RegDoc) -> Result<bool, String> {
    let mut changed = false;
    let wanted: Vec<(String, Value)> = reg
        .0
        .range(STY_PREFIX.to_string()..)
        .take_while(|(k, _)| k.starts_with(STY_PREFIX))
        .map(|(k, v)| (k[STY_PREFIX.len()..].to_string(), v.clone()))
        .collect();
    let mut nexts = Vec::new();
    for (name, v) in &wanted {
        let (names, now) = {
            let keys = Keys::new(doc);
            let names = keys.style_names();
            let now = names
                .iter()
                .position(|n| n == name)
                .map(|i| keys.style_value(i));
            (names, now)
        };
        if now.as_ref() == Some(v) {
            continue;
        }
        let mut v = v.clone();
        let o = v.as_object_mut().ok_or("스타일 값이 객체가 아니다")?;
        let mut added = false;
        let ps = match o.get("para_shape_id") {
            Some(Value::String(k)) => intern(doc, reg, &k.clone(), 0, &mut added)?,
            Some(x) => x.as_u64().unwrap_or(0) as usize,
            None => 0,
        };
        let cs = match o.get("char_shape_id") {
            Some(Value::String(k)) => intern(doc, reg, &k.clone(), 0, &mut added)?,
            Some(x) => x.as_u64().unwrap_or(0) as usize,
            None => 0,
        };
        let next = o.remove("next_style_id").unwrap_or(Value::Null);
        o.insert("para_shape_id".into(), json!(ps));
        o.insert("char_shape_id".into(), json!(cs));
        o.insert("next_style_id".into(), json!(0));
        let style: Style = serde_json::from_value(v).map_err(|e| format!("스타일 {name}: {e}"))?;
        let idx = match names.iter().position(|n| n == name) {
            Some(i) => {
                doc.doc_info.styles[i] = style;
                i
            }
            None => {
                if doc.doc_info.styles.len() >= u8::MAX as usize {
                    return Err("스타일이 너무 많다".into());
                }
                doc.doc_info.styles.push(style);
                doc.doc_info.styles.len() - 1
            }
        };
        nexts.push((idx, next));
        changed = true;
    }
    if changed {
        let names = Keys::new(doc).style_names();
        for (idx, next) in nexts {
            doc.doc_info.styles[idx].next_style_id = match &next {
                Value::String(n) => names
                    .iter()
                    .position(|x| x == n)
                    .and_then(|i| u8::try_from(i).ok())
                    .unwrap_or(idx as u8),
                x => x.as_u64().and_then(|n| u8::try_from(n).ok()).unwrap_or(0),
            };
        }
        doc.doc_info.raw_stream_dirty = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests;
