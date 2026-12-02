// ./lib/debug.js

let logs = [];

export function initDebugConsole() {
  if (!window.location.search.includes('dbg')) return;

  ['log', 'warn', 'error', 'info'].forEach((m) => {
    const orig = console[m].bind(console);
    console[m] = function (...args) {
      orig.apply(console, args);
      const line = `[${m.toUpperCase()}] ` + args.map((a) => {
        try {
          return typeof a === 'object' ? JSON.stringify(a) : String(a);
        } catch (e) {
          return String(a);
        }
      }).join(' ');

      logs.push(line);
      const el = document.getElementById('dbgOut');
      if (el) el.textContent = logs.join('\n');
    };
  });

  window.addEventListener('error', (e) => {
    console.error(`Uncaught: ${e.message} @ ${e.filename}:${e.lineno}`);
  });

  window.addEventListener('unhandledrejection', (e) => {
    console.error(`Promise rejected: ${e.reason}`);
  });

  (document.readyState === 'loading' ? (fn) => document.addEventListener('DOMContentLoaded', fn) : (fn) => fn())(() => {
    const div = document.createElement('div');
    div.innerHTML = `
      <div id="dbgBox" class="u-x29">
        <div class="u-x28">
          <strong>🐛 DEBUG</strong>
          <button id="dbgClose">✕</button>
        </div>
        <pre id="dbgOut" class="u-x27"></pre>
      </div>`;
    document.body.appendChild(div);
    document.getElementById('dbgClose')?.addEventListener('click', () => { document.getElementById('dbgBox').classList.add('d-none'); });
    console.log(`Debug ready — URL: ${location.href}`);
  });
}