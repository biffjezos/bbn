# Translations (i18n)

Every language is a folder with one TOML file of messages:

```
i18n/
  en/messages.toml     <- the reference language (always required)
  de/messages.toml     <- add a language = add a folder
  de-AT/messages.toml  <- optional regional variant
```

The server loads every `i18n/<lang>/*.toml` at startup (set `I18N_DIR` to use another location). The folder name is the
language code (`de`, `fr`, `th`, `pt-BR`, ...). A regional folder such as `de-AT` is used for users of that region;
anyone else asking for `de-CH` gets `de`, and a missing key falls back to English, then to the key itself (visible but
harmless).

## One message per line

```toml
favourites.compass.tooltip = "Track distance on the map"
login.submit.button        = "Log in"
favourites.limit.notice    = "You can track up to {max} people at once."
```

- Key = `<page>.<element>.<type>`: lower case, digits and `_`, at least three parts.
  - page: where it appears (`nav`, `menu`, `map`, `favourites`, `messages`, `thread`, `profile`, `settings`, `admin`, `login`, ...)
  - element: what it is (`compass`, `submit`, `nickname`)
  - type: `title`, `heading`, `label`, `button`, `tooltip`, `placeholder`, `text`, `hint`, `error`, `notice`, `option`,
    `aria`, `confirm`, `status`
- `{name}` marks a value filled in by the app: keep it exactly, you may move it within the sentence.
- `meta.language.aliases = "zh-hk, zh-mo"` (optional, only where needed): other browser language tags that should select this
  language, e.g. Cantonese for Hong Kong browsers that send `zh-HK`.
- Some messages contain a little HTML (for example a coloured part of a heading, `<span class="accent-pink">…</span>`):
  keep the tags, translate the words. The key `meta.language.name` is the language's own name in the language switcher
  ("Deutsch", "Français", "ไทย").
- Escape `"` as `\"` and `\` as `\\`. Use real UTF-8 characters (…, —, é, ไ).

## Adding a language

1. Copy `i18n/en/messages.toml` to `i18n/<code>/messages.toml` and set `meta.language.name`.
2. Translate the values. Keys you leave out show the English text.
3. Run `cd services && cargo test -p server` — it checks every key used by the pages and scripts exists in English, that
   keys follow the convention and are defined once. (A missing translation is allowed; an unknown key is a test failure
   once the check for other languages is enabled.)
4. Deploy. The language shows up in the language menu (guests) and in Settings (users).

## How a language is chosen

1. the language saved on the account (it is applied at login),
2. else the `bbn_lang` cookie set by the language menu,
3. else the browser's `Accept-Language`,
4. else English.

## Adding text in the code

- Templates: `{{ t(key="page.element.type") }}`, with values `{{ t(key="x.y.z", max=5) }}`.
- Scripts: `import { t } from './i18n.js'` then `t('page.element.type', { max: 5 })`; the admin page (a classic script)
  uses `bbnT('…')`.
- Always write the key as a literal string (never build it with `+`), and add it to `i18n/en/messages.toml`.
- Texts that come from the server's API (error messages) are not translated yet.
