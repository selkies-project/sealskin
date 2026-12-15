/**
 * The page a dashboard's frame widget is written into. The server serves it
 * sandboxed (`WIDGET_FRAME_CSP`): an origin of its own, with no cookie, no
 * storage, and no handle on the page around it. The home page posts the
 * administrator's HTML here once, with the port its later answers come
 * over, and this page becomes it.
 *
 * The widget's script reads `window.sealskin`: `data` is the answer of the
 * widget's `source`, `theme` the page's colors, and `onData(callback)` is
 * called with each later answer.
 * @module
 */
import { isRecord } from '../lib/narrow.ts';

(() => {
  const PREAMBLE = (state: unknown): string => `<script>(() => {
    const listeners = [];
    const state = ${JSON.stringify(state).replace(/</g, '\\u003c')};
    window.sealskin = { data: state.data, theme: state.theme, onData(callback) { listeners.push(callback); } };
    window.addEventListener('sealskin-widget-data', (event) => {
      window.sealskin.data = event.data;
      listeners.forEach((callback) => callback(event.data));
    });
  })();</script>`;
  const BASE = `<style>html{color-scheme:dark}body{margin:0;padding:12px;font:14px/1.45 Inter,system-ui,sans-serif;color:#eaf0f8;background:transparent}a{color:inherit}</style>`;

  // The sandbox gives this page an opaque origin, but its address is the home page's: the parent
  // is the one window of that origin that holds it.
  function take(event: MessageEvent<unknown>): void {
    if (event.origin !== window.location.origin || event.source !== window.parent) return;
    if (!isRecord(event.data) || event.data.type !== 'sealskin-widget') return;
    window.removeEventListener('message', take);
    const { html, data, theme } = event.data;
    const [port] = event.ports;
    document.open();
    document.write(PREAMBLE({ data, theme }) + BASE + String(html || ''));
    document.close();
    if (port) port.onmessage = (answer: MessageEvent<unknown>) => window.dispatchEvent(new MessageEvent('sealskin-widget-data', { data: answer.data }));
  }
  window.addEventListener('message', take);
  window.parent.postMessage({ type: 'sealskin-widget-ready' }, window.location.origin);
})();
