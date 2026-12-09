/**
 * PPM host 모드 설치 — main.ts 가 한 번 부른다.
 * 부모 창 연결·정책 게이트·메뉴 숨김·글꼴 보관소를 편집기에 붙인다. 순수 로직은 host-bridge·command-policy 에 있다.
 */
import type { CommandGate } from '../command/dispatcher.ts';
import { isExternalLinkBlockedBy } from './external-link.ts';
import { isCommandAllowed, sanitizeOverrides, type CommandOverrides } from './command-policy.ts';
import { createHostBridge, type SaveSnapshot, type HwpFormat } from './host-bridge.ts';
import { CONTROL_BINDINGS } from './control-commands.ts';
import { CONTAINER_SELECTOR, PRUNE_ROOTS, SEPARATOR_SELECTOR, TRIGGER_SELECTOR, pruneChrome, type PruneRules } from './menu-prune.ts';
import { gotoLocation, type GotoHit } from './host-goto.ts';
import { PpmHostFonts } from './host-fonts.ts';
import { setHostOutput } from './host-output.ts';
import { isHostConnected, PPM_HOST_MARKER } from './host-mode.ts';
import { getViewOptions, isReadOnlyAllowed, setEditHold, setViewOptions, type ViewOptions } from './view-state.ts';
import { createCollabSync, type CollabSync, type Place, type SyncEngine } from './collab-sync.ts';

/** 동시 편집이 쓰는 입력 처리기 부분(구조적 타입). */
interface CollabInput {
  setCollab(
    undo: { active(): boolean; undo(redo: boolean): boolean; canUndo(): boolean; canRedo(): boolean } | null,
    recorded: ((merged: boolean) => void) | null,
  ): void;
  getCollabSelection(): { anchor: Place; head: Place } | null;
  setCollabSelection(anchor: Place, head: Place): void;
  refreshAfterCollab(): void;
  setRemoteCursors(list: Array<{ conn: string; name: string; color: string; head: Place | null }>): void;
}

interface ReportArtifact { bytes: Uint8Array; contentLoss: { count: number; losses: SaveSnapshot['losses'] } }

export interface HostInstallOptions {
  dispatcher: { setGate(gate: CommandGate | null): void; setHandledHandler(handler: ((commandId: string) => void) | null): void };
  knownCommandIds(): string[];
  eventBus: { on(name: string, handler: (payload: any) => void): unknown };
  wasm: {
    fileName: string;
    requiresPasswordForSave: boolean;
    getSourceFormat(): string;
    exportHwpWithReport(): ReportArtifact;
    exportHwpxWithReport(): ReportArtifact;
    /** 문서 전체 찾기(문서 순서). includeCells=true 면 표 셀·글상자도 훑는다. */
    searchAllText(query: string, caseSensitive: boolean, includeCells: boolean): GotoHit[];
    getTableDimensions(sec: number, parentPara: number, controlIdx: number): unknown;
  };
  /** 찾은 자리를 선택하고 화면을 그 자리로 옮긴다. 입력 처리기가 없으면 false. */
  selectHit(hit: GotoHit): boolean;
  /** wasm 초기화. 실패하면 failed 를 보낸다. */
  initPromise: Promise<unknown>;
  /** 문서를 연다(저장 확인 없이 교체, 대화상자 억제). */
  loadDocument(name: string, bytes: Uint8Array): Promise<void>;
  /** 부모가 바이트를 받은 뒤 깨끗한 상태로 돌린다. */
  markSaved(name: string): Promise<unknown>;
  setFontProvider(provider: PpmHostFonts): void;
  /** 외부 링크 스위치를 편집기 링크 처리에 연결한다. */
  setExternalLinkBlocked(predicate: () => boolean): void;
  /** 보기 옵션이 바뀐 뒤 편집기 쪽 상태(입력 요소·변경 표시)를 맞춘다. 문서를 열기 전에 불린다. */
  onViewChanged(options: ViewOptions): void;
  /** 문서 변경 메서드 방어선을 켜고 끈다(열기가 끝난 뒤에 켠다). */
  setMutationGuard(on: boolean): void;
  /** chrome 숨김(메뉴·도구 상자·서식 막대·눈금자·상태 막대, zoomControls 면 확대 묶음만 남김)을 적용한다. */
  setChrome(view: ViewOptions): void;
  /** 동시 편집(open 옵션 sync). 지금 문서로 세션을 만들고, 입력 처리기(문서를 연 뒤에 생긴다)를 돌려준다. */
  collab?: {
    createEngine(rev: number, floor: number | undefined, meta: string, readOnly: boolean): SyncEngine;
    input(): CollabInput | null;
  };
}

/** 부모 없이 열었을 때 안내를 덮어 둔다. */
function showDisconnectedOverlay(): void {
  const el = document.createElement('div');
  el.setAttribute('role', 'alert');
  el.style.cssText = 'position:fixed;inset:0;z-index:2147483647;display:flex;align-items:center;justify-content:center;background:#fff;color:#222;font:16px/1.5 sans-serif;text-align:center;padding:24px';
  el.textContent = 'PPM에서 열어 주세요. 이 편집기는 PPM 화면 안에서만 사용할 수 있습니다.';
  document.body.appendChild(el);
}

/** 문맥 전용 묶음의 hidden 변화를 보는 관찰자. 다시 설치되면 이전 것을 해제한다. */
let hiddenObserver: MutationObserver | null = null;

/** 설치에 성공해 부모와 연결되면 true. */
export function installPpmHost(opts: HostInstallOptions): boolean {
  document.documentElement.setAttribute('data-ppm-host', PPM_HOST_MARKER);
  const framed = window.parent !== window;
  if (!isHostConnected({ search: window.location.search, framed })) {
    showDisconnectedOverlay();
    return false;
  }

  let overrides: CommandOverrides = sanitizeOverrides({});
  // 문서별 보기 옵션(읽기 전용이면 정책과 별개로 허용 목록 밖의 명령을 막는다).
  let viewReadOnly = false;
  const isAllowed = (id: string): boolean => isCommandAllowed(id, overrides) && (!viewReadOnly || isReadOnlyAllowed(id));
  const style = document.createElement('style');
  style.setAttribute('data-ppm-host-policy', '');
  document.head.appendChild(style);

  // 정책 대상 조작 요소(data-cmd 또는 대응표 selector)와 그 빈 껍데기를 숨긴다.
  const HIDE_ATTR = 'data-ppm-hide';
  const pruneRules: PruneRules<Element> = {
    leafBlocked: (el) => {
      const cmd = el.getAttribute('data-cmd');
      if (cmd) return !isAllowed(cmd);
      const bound = boundControls.get(el);
      return bound === undefined ? null : !isAllowed(bound);
    },
    isContainer: (el) => el.matches(CONTAINER_SELECTOR),
    isSeparator: (el) => el.matches(SEPARATOR_SELECTOR),
    isTrigger: (el) => el.matches(TRIGGER_SELECTOR),
    setHidden: (el, hidden) => { el.toggleAttribute(HIDE_ATTR, hidden); },
    isContextHidden: (el) => el.hasAttribute('hidden'),
  };
  let boundControls = new Map<Element, string>();

  const pruneAll = () => { for (const root of document.querySelectorAll(PRUNE_ROOTS)) pruneChrome(root, pruneRules); };

  // 막힌 명령의 메뉴·도구막대 표면을 숨긴다(실행은 게이트가 따로 막는다).
  const refreshHiddenSurfaces = () => {
    const known = opts.knownCommandIds().filter((id) => /^[A-Za-z0-9_.:-]+$/.test(id));
    // 정책이 막은 명령은 하나씩 숨긴다. 읽기 전용이면 허용 목록 밖 전부를 규칙 하나로 숨겨(허용 id 만 :not 으로 뺀다)
    // 막힌 명령 수만큼 규칙을 만들지 않는다.
    const rules = known
      .filter((id) => !isCommandAllowed(id, overrides))
      .map((id) => `[data-cmd="${id}"]{display:none!important}`);
    if (viewReadOnly) {
      const keep = known.filter((id) => isReadOnlyAllowed(id)).map((id) => `:not([data-cmd="${id}"])`).join('');
      rules.push(`[data-cmd]${keep}{display:none!important}`);
    }
    rules.push(`[${HIDE_ATTR}]{display:none!important}`);
    style.textContent = rules.join('\n');
    boundControls = new Map();
    for (const b of CONTROL_BINDINGS) {
      for (const el of document.querySelectorAll(b.selector)) boundControls.set(el, b.commandId);
    }
    pruneAll();
  };
  // 편집기가 문맥 전용 묶음(회전·머리말·각주)을 hidden 으로 켜고 끌 때 빈 띠 판정을 다시 한다.
  // 우리 숨김은 data-ppm-hide 라 이 관찰을 다시 부르지 않는다(되먹임 없음).
  // 정리 대상 영역(PRUNE_ROOTS)만 보고, 속성이 실제로 켜지거나 꺼질 때만 다시 계산한다
  // (hidden = true 를 같은 값으로 다시 쓰는 경우는 건너뛴다). 다시 설치하면 이전 관찰자는 해제한다.
  let pruneQueued = false;
  hiddenObserver?.disconnect();
  hiddenObserver = new MutationObserver((records) => {
    const changed = records.some((r) => (r.oldValue === null) === (r.target as Element).hasAttribute('hidden'));
    if (!changed || pruneQueued) return;
    pruneQueued = true;
    queueMicrotask(() => { pruneQueued = false; pruneAll(); });
  });
  for (const root of document.querySelectorAll(PRUNE_ROOTS)) {
    hiddenObserver.observe(root, { subtree: true, attributes: true, attributeFilter: ['hidden'], attributeOldValue: true });
  }

  const fonts = new PpmHostFonts();
  opts.setFontProvider(fonts);
  opts.setExternalLinkBlocked(() => isExternalLinkBlockedBy(overrides));

  const collab = opts.collab ? installCollab(opts, opts.collab) : undefined;

  const bridge = createHostBridge({
    post: (message, transfer) => window.parent.postMessage(message, window.location.origin, transfer),
    ready: () => opts.initPromise.then(() => undefined),
    openDocument: async (name, bytes) => {
      await opts.loadDocument(name, bytes);
      if (opts.wasm.getSourceFormat() !== 'hwp' && opts.wasm.getSourceFormat() !== 'hwpx') {
        throw new Error('HWP·HWPX 가 아닌 문서입니다');
      }
      // 입력 처리기는 첫 문서를 연 뒤에 생긴다. 열 때마다 연결한다(같은 값이라 거듭 불러도 된다).
      if (collab) {
        opts.collab?.input()?.setCollab(
          { active: collab.active, undo: collab.undo, canUndo: collab.canUndo, canRedo: collab.canRedo },
          (merged) => collab.edited(merged),
        );
      }
    },
    setOverrides: (next) => { overrides = next; refreshHiddenSurfaces(); },
    exportCurrent: (): SaveSnapshot => {
      const w = opts.wasm;
      // 암호 문서는 부모가 열 수 없으므로 저장을 거절한다(암호화 기능은 막혀 있다).
      if (w.requiresPasswordForSave) throw new Error('password-protected');
      const source = w.getSourceFormat();
      if (source !== 'hwp' && source !== 'hwpx') throw new Error('unsupported-format');
      const format: HwpFormat = source;
      const artifact = format === 'hwpx' ? w.exportHwpxWithReport() : w.exportHwpWithReport();
      return {
        format, name: w.fileName, bytes: artifact.bytes,
        losses: artifact.contentLoss.losses, lossCount: artifact.contentLoss.count,
      };
    },
    markSaved: async (name) => { await opts.markSaved(name); },
    addFonts: async (list) => fonts.add(list),
    applyView: (view) => {
      viewReadOnly = view.readOnly;
      setViewOptions(view);
      opts.setChrome(view);
      opts.onViewChanged(view);
      refreshHiddenSurfaces();
    },
    setMutationGuard: (on) => opts.setMutationGuard(on),
    collab,
    goto: (location) => gotoLocation(location, {
      findHits: (text) => opts.wasm.searchAllText(text, true, true),
      // 표가 아닌 컨트롤이면 던진다 — 글상자 일치를 가려내는 데 쓴다.
      isTable: (sec, parentPara, ctrlIdx) => {
        try { opts.wasm.getTableDimensions(sec, parentPara, ctrlIdx); return true; } catch { return false; }
      },
      select: (hit) => opts.selectHit(hit),
    }),
  });

  // 게이트는 isEnabled(메뉴 상태 조회)에서도 불리므로 판정만 한다. 저장은 파일 > 저장이 실제로 실행될 때만 부모로 넘긴다.
  const gate: CommandGate = (id) => {
    if (!isAllowed(id)) return 'deny';
    return id === 'file:save' ? 'handled' : 'allow';
  };
  opts.dispatcher.setGate(gate);
  opts.dispatcher.setHandledHandler((id) => {
    if (id === 'file:save') void bridge.saveFromUser();
  });
  // 정책으로 켠 다른 형식 저장·내보내기도 부모로 넘긴다.
  setHostOutput((file) => bridge.sendOutput(file));
  refreshHiddenSurfaces();

  // 같은 출처의 부모 창이 보낸 메시지만 받는다.
  window.addEventListener('message', (event) => {
    if (event.source !== window.parent || event.origin !== window.location.origin) return;
    bridge.handle(event.data);
  });

  opts.eventBus.on('document-dirty-changed', (payload: { dirty: boolean }) => bridge.sendDirty(payload.dirty));

  opts.initPromise.then(
    () => bridge.sendReady(),
    (e) => bridge.sendInitFailed(e),
  );
  return true;
}

/**
 * 동시 편집 진행자를 편집기에 붙인다: 편집 이벤트·캐럿 이동·한글 조합을 알리고, 세션이 문서를 바꾸면 다시 그린다.
 */
function installCollab(opts: HostInstallOptions, c: NonNullable<HostInstallOptions['collab']>): CollabSync {
  // 세션이 바꾼 문서를 다시 그리는 동안 나는 편집 이벤트는 내 편집이 아니다.
  let refreshing = false;
  let refreshQueued = false;
  const sync = createCollabSync({
    post: (m) => window.parent.postMessage(m, window.location.origin),
    create: (rev, floor, meta, readOnly) => c.createEngine(rev, floor, meta, readOnly),
    now: () => performance.now(),
    setTimer: (ms, fn) => window.setTimeout(fn, ms),
    clearTimer: (h) => window.clearTimeout(h as number),
    // 명령 기록 도중에 불릴 수 있어 화면 갱신은 지금 작업이 끝난 뒤 한 번만 한다.
    changed: () => {
      if (refreshQueued) return;
      refreshQueued = true;
      queueMicrotask(() => {
        refreshQueued = false;
        refreshing = true;
        try { c.input()?.refreshAfterCollab(); } finally { refreshing = false; }
      });
    },
    selection: () => c.input()?.getCollabSelection() ?? null,
    setSelection: (s) => c.input()?.setCollabSelection(s.anchor, s.head),
    drawCursors: (list) => c.input()?.setRemoteCursors(list.map((x) => ({ conn: x.conn, name: x.name, color: x.color, head: x.head }))),
    setEditHold: (on) => {
      setEditHold(on);
      opts.onViewChanged(getViewOptions());
    },
    notice: (text) => console.warn('[hwpcraft] 동시 편집:', text),
  });
  opts.eventBus.on('document-mutated', () => { if (!refreshing) sync.mutated(); });
  opts.eventBus.on('cursor-rect-updated', () => sync.caretMoved());
  opts.eventBus.on('document-changed', () => sync.redraw());
  // 조합 중에는 받은 변경을 쥔다. 끝은 편집기의 compositionend 처리(조합 기록)가 끝난 뒤에 알린다.
  document.addEventListener('compositionstart', () => sync.compositionStart(), true);
  document.addEventListener('compositionend', () => { window.setTimeout(() => sync.compositionEnd(), 0); }, true);
  return sync;
}
