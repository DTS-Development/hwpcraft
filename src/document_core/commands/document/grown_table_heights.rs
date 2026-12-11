//! 저장할 때 내용이 넘친 표의 높이(sz)를 실제 행 높이 합으로 적는다.
//!
//! 한컴은 칸 높이(cellSz)는 선언값 그대로 두고 표 높이만 키워 저장한다. 다시 열 때 행 높이는
//! 내용으로 다시 재므로, 넘친 행만 커지고 다른 행은 선언 높이를 지킨다.
use crate::document_core::DocumentCore;
use crate::model::control::Control;
use crate::model::document::Document;
use crate::model::paragraph::{LineSeg, Paragraph};
use crate::model::table::Table;
use crate::renderer::height_measurer::{HeightMeasurer, MeasuredTable};
use crate::renderer::px_to_hwpunit;

fn content_height(measured: &MeasuredTable, dpi: f64) -> u32 {
    let rows = measured.cumulative_heights.last().copied().unwrap_or(0.0);
    px_to_hwpunit(rows, dpi).max(0) as u32
}

fn grown(declared: u32, content: u32) -> Option<u32> {
    (content > declared).then_some(content)
}

/// rhwp가 다시 짠 칸 문단이 있는 표인가. 한컴이 저장한 줄을 그대로 가진 표는 그 높이(sz)가
/// 한컴 조판값이므로 rhwp 측정으로 덮어쓰지 않는다. 본문 표는 이번 편집의 재조판 표시도 본다.
fn has_reflowed_cell_text(table: &Table) -> bool {
    table
        .cells
        .iter()
        .flat_map(|cell| &cell.paragraphs)
        .any(|paragraph| {
            // 재조판은 저장 태그를 보존하면서 새 줄·공백 규칙을 함께 발행할 수도 있다.
            // 그 발행 출처를 소비해야 중첩 셀의 정상 저장 태그를 미편집으로 오인하지 않는다.
            paragraph
                .layout_space_metrics
                .iter()
                .zip(&paragraph.line_segs)
                .any(|((start, _), line)| *start == line.text_start)
                || paragraph.line_segs.is_empty()
                || paragraph
                    .line_segs
                    .iter()
                    .any(|seg| seg.tag & LineSeg::TAG_IMPLEMENTATION_PROPERTY != 0)
        })
}

impl DocumentCore {
    pub(super) fn grown_table_heights(&self) -> Vec<Option<u32>> {
        match self.grown_table_heights_with_storage(&crate::storage::Unbounded) {
            Ok(value) => value,
            Err(never) => match never {},
        }
    }

    /// 본문은 현재 측정 결과를 재사용한다. 자식 표도 같은 정책으로 재며, 편집한
    /// 내용이 없는 표의 원본 높이를 다시 쓰지 않는다. 셀의 선언 높이는 보존한다.
    pub(super) fn grown_table_heights_with_storage<S: crate::storage::Storage>(
        &self,
        storage: &S,
    ) -> Result<Vec<Option<u32>>, S::Error> {
        self.grown_heights(storage, false)
    }

    /// `fresh`면 본문 표도 자식 표처럼 새로 잰다. 현재 측정 결과는 편집 세션에서 행마다 로드 때
    /// 배분을 하한으로 두므로(`floor_rows_to_prev`), 행 합이 선언 높이보다 커서 부를 때마다 표가 자란다.
    fn grown_heights<S: crate::storage::Storage>(
        &self,
        storage: &S,
        fresh: bool,
    ) -> Result<Vec<Option<u32>>, S::Error> {
        let mut out = storage.vec(0)?;
        let profile = self.effective_layout_profile();
        let measurer = HeightMeasurer::new(self.dpi)
            .with_hwp3_variant(profile.hwp3_layout())
            .with_stored_geometry_policy(profile.stored_geometry_policy())
            .with_native_hwp5(profile.hwp5_stored_pagination_layout())
            .with_hwpx_stored_layout(profile.hwpx_stored_layout())
            .with_hwp5_origin_hwpx(profile.hwp5_origin_hwpx())
            .with_session_edited(profile.session_edited())
            .with_render_normalization(std::sync::Arc::clone(&self.render_normalization.overlay));
        for (section_idx, section) in self.document.sections.iter().enumerate() {
            for (para_idx, paragraph) in section.paragraphs.iter().enumerate() {
                for (control_idx, control) in paragraph.controls.iter().enumerate() {
                    let Control::Table(table) = control else {
                        continue;
                    };
                    let reflowed = || {
                        has_reflowed_cell_text(table)
                            || self.table_text_reflowed_path_exists(
                                section_idx,
                                para_idx,
                                control_idx,
                            )
                    };
                    let content = if fresh && reflowed() {
                        let measured = measurer.measure_table_with_storage(
                            table,
                            para_idx,
                            control_idx,
                            &self.styles,
                            storage,
                        )?;
                        Some(content_height(&measured, self.dpi))
                    } else if fresh {
                        None
                    } else {
                        self.measured_tables
                            .get(section_idx)
                            .and_then(|tables| {
                                tables.iter().find(|m| {
                                    m.para_index == para_idx && m.control_index == control_idx
                                })
                            })
                            .filter(|_| reflowed())
                            .map(|m| content_height(m, self.dpi))
                    };
                    storage.push(
                        &mut out,
                        content.and_then(|value| grown(table.common.height, value)),
                    )?;
                    self.push_nested_grown_heights_with_storage(
                        &table.cells,
                        &measurer,
                        &mut out,
                        storage,
                    )?;
                }
            }
        }
        Ok(out)
    }

    fn push_nested_grown_heights_with_storage<S: crate::storage::Storage>(
        &self,
        cells: &[crate::model::table::Cell],
        measurer: &HeightMeasurer,
        out: &mut Vec<Option<u32>>,
        storage: &S,
    ) -> Result<(), S::Error> {
        // 형제 표의 원본 순서와 apply 순서를 보존하는 깊이 우선 순회다.
        for cell in cells {
            for paragraph in &cell.paragraphs {
                for control in &paragraph.controls {
                    let Control::Table(table) = control else {
                        continue;
                    };
                    storage.bytes(0)?;
                    let height = if has_reflowed_cell_text(table) {
                        let measured = measurer.measure_table_with_storage(
                            table,
                            0,
                            0,
                            &self.styles,
                            storage,
                        )?;
                        grown(table.common.height, content_height(&measured, self.dpi))
                    } else {
                        None
                    };
                    storage.push(out, height)?;
                    self.push_nested_grown_heights_with_storage(
                        &table.cells,
                        measurer,
                        out,
                        storage,
                    )?;
                }
            }
        }
        Ok(())
    }
}

/// `grown_table_heights`와 같은 순서로 저장 사본의 표 높이를 키운다.
pub(super) fn apply_grown_table_heights(document: &mut Document, heights: &[Option<u32>]) {
    apply_by_section(document, heights);
}

/// 표 높이를 키우고 바뀐 구역 번호를 돌려준다.
/// 높이를 적고, 높이가 바뀐 표를 담은 본문 문단(구역, 문단)을 돌려준다.
fn apply_by_section(document: &mut Document, heights: &[Option<u32>]) -> Vec<(usize, usize)> {
    fn walk(
        paragraphs: &mut [Paragraph],
        heights: &mut std::slice::Iter<'_, Option<u32>>,
        changed: &mut bool,
    ) {
        for paragraph in paragraphs {
            for control in &mut paragraph.controls {
                let Control::Table(table) = control else {
                    continue;
                };
                if let Some(Some(height)) = heights.next() {
                    table.sync_ctrl_height(*height);
                    *changed = true;
                }
                for cell in &mut table.cells {
                    walk(&mut cell.paragraphs, heights, changed);
                }
            }
        }
    }
    let mut heights = heights.iter();
    let mut out = Vec::new();
    for (si, section) in document.sections.iter_mut().enumerate() {
        for (pi, paragraph) in section.paragraphs.iter_mut().enumerate() {
            let mut changed = false;
            walk(std::slice::from_mut(paragraph), &mut heights, &mut changed);
            if changed {
                out.push((si, pi));
            }
        }
    }
    out
}

impl DocumentCore {
    /// 동시 편집: 저장할 때 키울 표 높이를 살아 있는 문서에도 적는다. 그러면 문서가 저장→다시 열기
    /// 모습과 같아져, 동기화 상태(저장본과 같은 값)가 사이트마다 같은 높이를 싣는다. 바뀐 구역은
    /// 다시 조판한다(다시 열기와 같은 배치).
    /// 다시 열 때 고쳐질 칸 폭을 지금 문서에 미리 고친다(`from_parsed_document`의
    /// `restore_stored_cell_frame_widths`와 같은 계산). 폭이 바뀐 구역만 다시 조판한다.
    /// 동시 편집은 문서가 늘 저장본과 같아야 해서 잡기 전에 부른다.
    pub(crate) fn settle_stored_cell_frame_widths(&mut self) {
        let rounding_hu = px_to_hwpunit(0.5, crate::renderer::DEFAULT_DPI) as u32;
        let para_shapes = self.document.doc_info.para_shapes.clone();
        for si in 0..self.document.sections.len() {
            let mut changed = false;
            let restore = |node: &mut crate::model::identity::walk::Node<'_>| {
                if let crate::model::identity::walk::Node::Control(Control::Table(table)) = node {
                    let before: Vec<u32> = table.cells.iter().map(|c| c.width).collect();
                    table.restore_stored_cell_frame_widths(rounding_hu, &para_shapes);
                    changed |= table.cells.iter().map(|c| c.width).ne(before);
                }
                Ok(())
            };
            if crate::model::identity::walk::walk(
                &mut self.document.sections[si].paragraphs,
                restore,
            )
            .is_err()
            {
                continue;
            }
            if changed {
                self.document.sections[si].raw_stream = None;
                self.rebuild_section(si);
            }
        }
    }

    /// 동시 편집 맞춤이라 본문 표도 새로 잰다: 참가자마다 다른 편집 이력(로드 때 행 배분)에 기대지 않고,
    /// 다시 불러도 높이가 그대로다.
    pub(crate) fn settle_grown_table_heights(&mut self) {
        let heights = match self.grown_heights(&crate::storage::Unbounded, true) {
            Ok(value) => value,
            Err(never) => match never {},
        };
        if heights.iter().all(Option::is_none) {
            return;
        }
        // 표 높이는 그 표를 담은 본문 문단의 조판만 바꾼다(편집기의 칸 입력처럼). 구역 전체를 다시 짜지 않는다.
        let changed = apply_by_section(&mut self.document, &heights);
        if changed.is_empty() {
            return;
        }
        self.rebuild_resolved_styles();
        self.flush_cell_format_vpos();
        for (si, pi) in changed {
            self.document.sections[si].raw_stream = None;
            self.recompose_paragraph(si, pi);
        }
        self.paginate();
    }
}
