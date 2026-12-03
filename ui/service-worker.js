// ============================================================
// bOOmbOOm.NOW! — service-worker.js
// Full cache + fetch handling with offline fallbacks
// ============================================================

const CACHE_NAME = 'app-v22';
const ASSETS = [
    '/',
    '/donate/',
    //'/messages',
    //'/favourites',
    //'/profile',
    //'/settings',
    '/assets/icons/icon-192.png',
    '/assets/icons/icon-512.png',
    '/assets/icons/icon-1024.png',
    '/scripts/boomboom.js',
    //'/scripts/lib/api.js',
    //'/scripts/lib/auth.js',
    //'/scripts/lib/blocks.js',
    '/scripts/lib/crypto-worker.js',
    '/scripts/lib/crypto.js',
    //'/scripts/lib/favourites.js',
    '/scripts/lib/geo.js',
    '/scripts/lib/lock.js',
    '/scripts/lib/session-state.js',
    '/scripts/lib/map.js',
    '/scripts/lib/opaque-client.js',
    '/scripts/lib/password-normalize.js',
    '/scripts/opaque-client/hmmly_auth_wasm.js',
    '/scripts/keys-client/hmmly_keys_wasm.js',
    //'/scripts/profile.js',
    //'/scripts/settings.js',
    //'/scripts/warmup.js',
    '/styles/colours.css',
    '/styles/fonts.css'
];

self.addEventListener('install', event => {
    event.waitUntil(
        caches.open(CACHE_NAME).then(async cache => {
            for (const url of ASSETS) {
                try {
                    // 'reload' bypasses the HTTP cache, so a new version never pre-caches stale files.
                    await cache.add(new Request(url, { cache: 'reload' }));
                } catch (err) {
                    console.warn('Failed to cache:', url, err);
                }
            }
        }).then(() => self.skipWaiting())
    );
});

// Activate: clean old caches
self.addEventListener('activate', event => {
    event.waitUntil(
        caches.keys().then(keys =>
            Promise.all(keys.filter(key => key !== CACHE_NAME)
                .map(key => caches.delete(key))
            )
        ).then(() => self.clients.claim())
    );
    console.log('Service Worker activated');
});

// Fetch strategy
//  - Scripts, styles and translations: network first (revalidated), so a deploy reaches users right
//    away. The cache is only a fallback when offline. (Cache-first used to keep serving
//    old scripts, e.g. a stale map.js next to newer files.)
//  - Pages (navigations): network first; offline falls back to the cached '/'.
//    Pages are never added to the cache: they contain per-user data.
//  - API, WebSocket, non-GET and cross-origin requests are left to the browser.
//  - Everything else (icons, fonts, ...): cache first.
const OFFLINE_HTML = () => new Response('<h1>Offline</h1>', { headers: { 'Content-Type': 'text/html' } });

self.addEventListener('fetch', event => {
    const req = event.request;
    if (req.method !== 'GET') return;
    const url = new URL(req.url);
    if (url.origin !== self.location.origin) return;
    if (url.pathname.startsWith('/api/') || url.pathname.startsWith('/ws/')) return;

    if (req.mode === 'navigate') {
        event.respondWith(
            fetch(req).catch(async () => (await caches.match('/')) || OFFLINE_HTML())
        );
        return;
    }

    if (url.pathname.startsWith('/scripts/') || url.pathname.startsWith('/styles/') || url.pathname.startsWith('/i18n/')) {
        event.respondWith(
            fetch(req, { cache: 'no-cache' })
                .then(res => {
                    if (res && res.ok) {
                        const copy = res.clone();
                        caches.open(CACHE_NAME).then(c => c.put(req, copy)).catch(() => {});
                    }
                    return res;
                })
                .catch(async () => (await caches.match(req)) || new Response('', { status: 503, statusText: 'Service Unavailable' }))
        );
        return;
    }

    event.respondWith(
        caches.match(req).then(hit => hit || fetch(req).catch(err => {
            console.error('Fetch failed for:', req.url, err);
            return new Response('', { status: 503, statusText: 'Service Unavailable' });
        }))
    );
});
