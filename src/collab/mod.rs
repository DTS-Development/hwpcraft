//! 같은 곳 동시 편집(ppm `sync`, 서버 순서 OT).
//!
//! 문서(`Document`)를 동시 편집 상태(craft-collab-ot의 서식 텍스트 Delta·레지스터·목록)로 투영하고,
//! 편집 전후의 차분을 op로 뽑고, 원격 op를 문서에 다시 맞춘다. 설계는 dts-craft 쪽 기록
//! `sim-impl-hwp.md`를 따른다.
//!
//! 이 모듈의 정보(개체 id 등)는 HWP 레코드에 들어가지 않는다 — 내보낸 문서에는 동기화 자료가 없다.

pub mod cursor;
pub mod engine;
pub mod formats;
pub mod hidden;
pub mod history;
mod memo;
pub mod object;
pub mod table;
pub mod reconcile;
pub mod section;
pub mod session;
pub mod state;
pub mod story;
