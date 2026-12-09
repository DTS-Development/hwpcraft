/**
 * wasm `HwpSync`를 `SyncEngine`으로 감싼다. 매번 지금 문서(`doc()`)를 넘긴다: 다시 열기(reset)로 문서가
 * 바뀌어도 같은 세션이 새 문서를 고친다. main.ts 만 쓴다(순수 모듈은 wasm 을 모른다).
 */
import { HwpSync, type HwpDocument } from '@wasm/rhwp.js';
import type { Place, Pos, SyncEngine, Tick } from './collab-sync.ts';

const EMPTY: Tick = { out: [], notices: [], changed: false, canUndo: false, canRedo: false, waiting: false, resyncing: false, wakeIn: null };

export function createSyncEngine(
  doc: () => HwpDocument | null,
  rev: number,
  floor: number | undefined,
  meta: string,
  readOnly: boolean,
): SyncEngine {
  const first = doc();
  if (!first) throw new Error('문서가 로드되지 않았습니다');
  const sync = new HwpSync(first, rev, floor, meta, readOnly);
  const parse = (s: string): Tick => JSON.parse(s) as Tick;
  // 문서가 없으면(열기 사이) 아무것도 하지 않은 결과를 돌려준다.
  const on = (run: (d: HwpDocument) => string): Tick => {
    const d = doc();
    return d ? parse(run(d)) : EMPTY;
  };
  return {
    message: (m, now) => on((d) => sync.message(d, JSON.stringify(m), now)),
    edited: (merge, now) => on((d) => sync.edited(d, merge, now)),
    undo: (redo, now) => on((d) => sync.undo(d, redo, now)),
    pump: (now) => on((d) => sync.pump(d, now)),
    welcome: (f) => sync.welcome(f),
    reset: (r, f, m, now) => on((d) => sync.reset(d, r, f, m, now)),
    snapshot: () => {
      const d = doc();
      if (!d) throw new Error('not-sync');
      const s = sync.snapshot(d);
      try {
        return { bytes: s.takeBytes(), meta: s.meta(), rev: s.rev() };
      } finally {
        s.free();
      }
    },
    posOf: (p: Place) => {
      const d = doc();
      const s = d ? sync.posOf(d, JSON.stringify(p)) : '';
      return s ? (JSON.parse(s) as Pos) : null;
    },
    placeOf: (p: Pos) => {
      const d = doc();
      const s = d ? sync.placeOf(d, JSON.stringify(p)) : '';
      return s ? (JSON.parse(s) as Place) : null;
    },
    setTracked: (l) => sync.setTracked(JSON.stringify(l)),
    tracked: () => JSON.parse(sync.tracked()) as Pos[],
    free: () => sync.free(),
  };
}
