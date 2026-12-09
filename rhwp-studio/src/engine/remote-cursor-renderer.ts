import type { CursorRect } from '@/core/types';
import { VirtualScroll } from '@/view/virtual-scroll';

/** 다른 사람 커서 하나: 그 사람 색의 세로 막대와 이름표. */
export interface RemoteCaret { conn: string; name: string; color: string; rect: CursorRect }

/** `#rrggbb`·`#rgb`만 받는다(부모가 준 값을 style에 그대로 넣지 않는다). */
const safeColor = (c: string): string => (/^#(?:[0-9a-fA-F]{3}){1,2}$/.test(c) ? c : '#888888');

/** PPM 동시 편집: 다른 사람 커서를 캐럿과 같은 층(#scroll-content)에 그린다. */
export class RemoteCursorRenderer {
  private layer: HTMLDivElement;
  private carets: RemoteCaret[] = [];

  constructor(private container: HTMLElement, private virtualScroll: VirtualScroll) {
    this.layer = document.createElement('div');
    this.layer.className = 'remote-cursors';
    this.layer.style.cssText = 'position:absolute;left:0;top:0;width:0;height:0;pointer-events:none;z-index:9;';
  }

  /** 새 목록으로 바꿔 그린다. */
  set(carets: RemoteCaret[], zoom: number): void {
    this.carets = carets;
    this.render(zoom);
  }

  /** 확대·스크롤·조판이 바뀐 뒤 같은 목록을 다시 놓는다. */
  render(zoom: number): void {
    const host = this.container.querySelector('#scroll-content') ?? this.container;
    if (this.layer.parentElement !== host) host.appendChild(this.layer);
    this.layer.replaceChildren();
    const contentWidth = (host as HTMLElement).clientWidth ?? 0;
    for (const c of this.carets) {
      const { pageIndex, x, y, height } = c.rect;
      const left = this.virtualScroll.getPageLeftResolved(pageIndex, contentWidth) + x * zoom;
      const top = this.virtualScroll.getPageOffset(pageIndex) + y * zoom;
      const color = safeColor(c.color);
      const bar = document.createElement('div');
      bar.style.cssText = `position:absolute;left:${left}px;top:${top}px;width:2px;height:${height * zoom}px;background:${color};`;
      const label = document.createElement('div');
      label.textContent = c.name;
      label.style.cssText = `position:absolute;left:${left}px;top:${top - 16}px;padding:0 4px;font:11px/16px sans-serif;`
        + `color:#fff;background:${color};border-radius:3px 3px 3px 0;white-space:nowrap;max-width:160px;overflow:hidden;text-overflow:ellipsis;`;
      this.layer.append(bar, label);
    }
  }
}
