use super::*;
use crate::document_core::DocumentCore;
use crate::model::style::{
    Alignment, BorderLine, BorderLineType, CenterLine, DiagonalLine, Fill, FillType, GradientFill,
    NativeFontProgram, NumberingHead, SubstFont, TabItem, UnderlineType,
};
use crate::model::text_paint::TextPaint;
use craft_collab_ot::reg::RegDoc;

fn blank() -> DocumentCore {
    let mut core = DocumentCore::new_empty();
    core.create_blank_document_native().expect("빈 문서");
    core
}

/// 모든 필드(HWPX 전용·serde가 건너뛰는 것 포함)를 기본값이 아니게 채운 항목들을 서식표 뒤에 붙인다.
/// 돌려주는 값: 붙인 (표, 번호)와 스타일 번호.
fn fill(doc: &mut Document) -> (Vec<(Tbl, usize)>, usize) {
    let info = &mut doc.doc_info;
    let mut made = Vec::new();
    let font = Font {
        raw_data: Some(vec![1, 2, 3]),
        name: "시험체".into(),
        alt_type: 1,
        is_embedded: true,
        bin_item_id_ref: "font1".into(),
        resolved_bin_data_id: None,
        alt_name: Some("대체".into()),
        type_info: Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]),
        default_name: Some("기본".into()),
        subst_font: Some(SubstFont {
            face: "바꿈".into(),
            font_type: 2,
            is_embedded: true,
            bin_item_id_ref: "font2".into(),
            resolved_bin_data_id: None,
        }),
        native_program: Some(NativeFontProgram::HanyangSinMyeongJo),
    };
    let mut font_ids = [0u16; 7];
    for (s, slot) in info.font_faces.iter_mut().enumerate() {
        font_ids[s] = slot.len() as u16;
        made.push((Tbl::Font(s), slot.len()));
        slot.push(font.clone());
    }
    let line = BorderLine {
        line_type: BorderLineType::ThinThickDouble,
        width: 7,
        color: 0x123456,
    };
    info.border_fills.push(BorderFill {
        raw_data: Some(vec![9]),
        attr: 5,
        borders: [line; 4],
        diagonal: DiagonalLine {
            diagonal_type: 2,
            width: 3,
            color: 0x654321,
        },
        center_line: CenterLine::Cross,
        fill: Fill {
            fill_type: FillType::Gradient,
            solid: None,
            gradient: Some(GradientFill {
                gradient_type: 2,
                angle: 45,
                center_x: 10,
                center_y: 20,
                blur: 3,
                step_center: 50,
                colors: vec![0xff, 0xff00],
                positions: vec![0, 100],
            }),
            image: None,
            alpha: 40,
        },
        three_d: true,
    });
    let bf = info.border_fills.len();
    made.push((Tbl::Border, bf - 1));
    info.tab_defs.push(TabDef {
        raw_data: None,
        attr: 3,
        tabs: vec![TabItem {
            position: 4000,
            tab_type: 2,
            fill_type: 1,
        }],
        auto_tab_left: true,
        auto_tab_right: true,
    });
    let tab = info.tab_defs.len() - 1;
    made.push((Tbl::Tab, tab));
    let cs = CharShape {
        text_paint: Some(TextPaint {
            fill: true,
            width_mpt: 500,
            stroke_color: 0xff,
            fill_alpha: 3,
            stroke_alpha: 4,
            line_join: 1,
            miter_limit_milli: 4000,
        }),
        raw_data: Some(vec![7]),
        font_ids,
        ratios: [90; 7],
        spacings: [-3; 7],
        relative_sizes: [110; 7],
        char_offsets: [2; 7],
        base_size: 1300,
        attr: 0x0000_1234,
        italic: true,
        bold: true,
        underline_type: UnderlineType::Top,
        outline_type: 1,
        shadow_type: 2,
        shadow_offset_x: 5,
        shadow_offset_y: -5,
        text_color: 0x0000ff,
        underline_color: 0x00ff00,
        shade_color: 0xabcdef,
        shadow_color: 0x111111,
        border_fill_id: bf as u16,
        strike_color: 0x222222,
        strikethrough: true,
        subscript: false,
        superscript: true,
        emboss: true,
        engrave: false,
        emphasis_dot: 3,
        underline_shape: 4,
        strike_shape: 5,
        kerning: true,
        use_font_space: true,
    };
    info.char_shapes.push(cs);
    let cs = info.char_shapes.len() - 1;
    made.push((Tbl::Char, cs));
    let mut numbering = Numbering {
        raw_data: None,
        start_number: 3,
        raw_para_heads: Some("<hh:paraHead level=\"1\"/>".into()),
        ..Default::default()
    };
    for (i, h) in numbering.heads.iter_mut().enumerate() {
        *h = NumberingHead {
            attr: i as u32,
            width_adjust: 1,
            text_distance: 2,
            char_shape_id: cs as u32,
            number_format: 3,
        };
    }
    numbering.level_formats[0] = "^1.".into();
    numbering.level_start_numbers[1] = 7;
    info.numberings.push(numbering);
    made.push((Tbl::Numbering, info.numberings.len() - 1));
    info.bullets.push(Bullet {
        raw_data: None,
        attr: 1,
        width_adjust: 2,
        text_distance: 3,
        char_shape_id: cs as u32,
        bullet_char: '■',
        image_bullet: 0,
        hwpx_image_without_ref: true,
        image_data: [1, 2, 3, 0],
        check_bullet_char: '☑',
        raw_para_head: Some("<hh:paraHead/>".into()),
    });
    let bullet = info.bullets.len();
    info.bullet_count = bullet as u32;
    made.push((Tbl::Bullet, bullet - 1));
    info.para_shapes.push(ParaShape {
        raw_data: Some(vec![1]),
        attr1: 0x10,
        margin_left: 100,
        margin_right: 200,
        indent: -300,
        spacing_before: 40,
        spacing_after: 50,
        line_spacing: 180,
        alignment: Alignment::Distribute,
        tab_def_id: tab as u16,
        numbering_id: bullet as u16,
        border_fill_id: bf as u16,
        border_spacing: [1, 2, 3, 4],
        attr2: 1,
        attr3: 2,
        line_spacing_v2: 170,
        head_type: HeadType::Bullet,
        para_level: 2,
        hwpx_plain_para_margin: true,
        hwpx_plain_para_margin_physical: true,
        break_latin_word: Some("HYPHENATION".into()),
        ..Default::default()
    });
    let ps = info.para_shapes.len() - 1;
    made.push((Tbl::Para, ps));
    info.styles.push(Style {
        raw_data: None,
        local_name: "시험 스타일".into(),
        english_name: "Test".into(),
        style_type: 0,
        next_style_id: 0,
        lang_id: 1042,
        para_shape_id: ps as u16,
        char_shape_id: cs as u16,
        lock_form: true,
    });
    (made, info.styles.len() - 1)
}

/// 값을 상태에 싣고 다른 문서에 풀어 넣어도 열쇠가 같다(아무 필드도 잃지 않는다).
#[test]
fn every_field_survives_the_trip_through_the_state() {
    let mut a = blank();
    let (made, style) = fill(&mut a.document);
    let mut b = blank();
    let mut reg = RegDoc::default();
    let ka = Keys::new(&a.document);
    for &(t, i) in &made {
        let key = ka.key(t, i).unwrap();
        let mut sets = Vec::new();
        ensure_key(&reg, &ka, &key, &mut sets).unwrap();
        for (k, v) in sets {
            reg.0.insert(k, v);
        }
        let slot = match t {
            Tbl::Font(s) => s,
            _ => 0,
        };
        let mut added = false;
        let j = intern(&mut b.document, &reg, &key, slot, &mut added).unwrap();
        assert_eq!(
            Keys::new(&b.document).key(t, j).as_deref(),
            Some(key.as_str()),
            "{t:?} 열쇠가 바뀌었다"
        );
        assert!(b.document.doc_info.raw_stream_dirty);
    }
    // 스타일: 이름으로 들어가고 모양은 열쇠로 이어진다.
    let name = &ka.style_names()[style];
    reg.0
        .insert(format!("{STY_PREFIX}{name}"), ka.style_value(style));
    assert!(sync_styles(&mut b.document, &reg).unwrap());
    let kb = Keys::new(&b.document);
    let j = kb.style_names().iter().position(|n| n == name).unwrap();
    assert_eq!(kb.style_value(j), ka.style_value(style));
    assert!(b.document.doc_info.styles[j].lock_form);
    // 한 번 더 맞춰도 바뀌는 것이 없다.
    assert!(!sync_styles(&mut b.document, &reg).unwrap());
}

/// 같은 값이 이미 있으면 붙이지 않고 그 번호를 쓴다.
#[test]
fn a_known_shape_is_found_not_added() {
    let a = blank();
    let mut b = blank();
    let ka = Keys::new(&a.document);
    let key = ka.key(Tbl::Char, 0).unwrap();
    let mut reg = RegDoc::default();
    let mut sets = Vec::new();
    ensure_key(&reg, &ka, &key, &mut sets).unwrap();
    reg.0.extend(sets);
    let n = b.document.doc_info.char_shapes.len();
    let mut added = false;
    assert_eq!(
        intern(&mut b.document, &reg, &key, 0, &mut added).unwrap(),
        0
    );
    assert!(!added);
    assert_eq!(b.document.doc_info.char_shapes.len(), n);
}

/// 값이 없는 열쇠·없는 그림 자료는 오류다(조용히 다른 모양으로 두지 않는다).
#[test]
fn a_missing_value_is_an_error() {
    let mut b = blank();
    let mut added = false;
    assert!(intern(&mut b.document, &RegDoc::default(), "cs.00", 0, &mut added).is_err());
    let mut reg = RegDoc::default();
    let mut v = Keys::new(&b.document).entry(Tbl::Border, 0).unwrap().1;
    v["fill"]["image"] = json!({"fill_mode": "TileAll", "brightness": 0, "contrast": 0, "effect": 0, "bin_data_id": "bin.ff"});
    reg.0.insert("k:bf.x".into(), v);
    let e = intern(&mut b.document, &reg, "bf.x", 0, &mut added).unwrap_err();
    assert!(e.contains("bin.ff"), "{e}");
}

/// 셈하는 리졸버: 바이트를 몇 번 풀었는지 센다.
#[derive(Debug)]
struct Counting(std::sync::atomic::AtomicUsize);

impl crate::model::bin_data::BinDataResolver for Counting {
    fn resolve(&self, _key: &str) -> Vec<u8> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        vec![1, 2, 3]
    }
}

/// 지연 그림 바이트는 `Keys`를 새로 만들어도 다시 풀어 해시하지 않는다. 리졸버가 바뀌면 다시 잰다.
#[test]
fn a_lazy_picture_is_hashed_once_across_keys() {
    use crate::model::bin_data::{BinDataBytes, BinDataContent};
    let r = std::sync::Arc::new(Counting(Default::default()));
    let content = |r: &std::sync::Arc<Counting>| BinDataContent {
        id: 1,
        data: BinDataBytes::Lazy { resolver: r.clone(), key: "BIN0001".into() },
        extension: "png".into(),
    };
    let info = crate::model::document::DocInfo::default();
    let bins = vec![content(&r)];
    let first = Keys::of(&info, &bins).bin_ref(1);
    for _ in 0..3 {
        assert_eq!(Keys::of(&info, &bins).bin_ref(1), first);
    }
    assert_eq!(r.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    // 같은 바이트의 다른 리졸버는 따로 잰다(값은 같다).
    let r2 = std::sync::Arc::new(Counting(Default::default()));
    assert_eq!(Keys::of(&info, &[content(&r2)]).bin_ref(1), first);
    assert_eq!(r2.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    // 이미 메모리에 있는 바이트는 같은 열쇠를 낸다.
    let loaded = BinDataContent { id: 1, data: BinDataBytes::Loaded(vec![1, 2, 3]), extension: "png".into() };
    assert_eq!(Keys::of(&info, &[loaded]).bin_ref(1), first);
}
