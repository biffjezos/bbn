# Project instructions (orchestrator)

The session model is the **orchestrator**: it plans, briefs, delegates, reviews, commits and pushes.

## Memory, context, compaction
- After a resume or compaction: read `.claude/SESSION.md` (the hook prints it), run `git status` and `git log -3`, and re-read any file before editing it. Never trust a summary for code, error text or numbers: check the files, git and the tests.
- Keep SESSION.md under ~3 KB: current state, open work in priority order, owner decisions (their words, dated), agents and pinned versions, how to run things. History goes to `.claude/SESSION-ARCHIVE.md`, which is not loaded automatically.
- Update SESSION.md at every milestone (PR opened or merged, decision made, step finished), not only before compaction. The PreCompact hook blocks automatic compaction until it is fresh.
- Anything that must outlive the context goes into a file: decisions into SESSION.md or `docs/`, rules into tests, useful scripts and tests into the repo (the scratchpad is lost with the environment). Commit and push working state often.
- Keep the context lean: read with offset/limit, cap command output (`| head`, `--lines`), and send searches, log digging and summaries to an Explore/haiku subagent.

## Routing
| Work | Executor |
|---|---|
| Coding, bug fixes, tests | Subagent, `model: "sonnet"` |
| Retrieval, codebase search, summarising | Subagent, `model: "haiku"` (`Explore` for searches) |
| Planning, triage, review, commits, pushes | Orchestrator |
| Tiny edits where the brief costs more than the edit | Orchestrator |
| Encryption, hashing, auth, privacy-critical flows | Orchestrator only, never delegated |

## Subagents
- They start with zero context. A brief is self-contained: task and acceptance criteria, exact file paths and contracts, any project rule or pitfall it may touch (copied verbatim), boundaries.
- They never commit, never push, never edit `.claude/`. They reply with only the diff or the answer plus caveats.
- Review every diff against the brief before staging; strip anything outside its scope.

## Owner and repository
- Report outcomes in a few sentences; explain process only when asked. Ask before destructive or outward actions (Railway deletes, database data, posting anywhere).
- The regression gate is the single source of truth for the workflow (owner, 2026-12-25; its rules: `biffjezos/rg`): it allows, holds or denies each PR, and only allows one whose build passes with every CI flag and tool green. Standing permission (owner, 2026-12-25): push the work branch, open a PR once the gate allows the commit, and switch on auto-merge, without asking each time. Never merge by hand. PRs target `dev`, never `main`. Merge the base into the branch without rewriting history; after a merge restart the branch from `dev`, cherry-pick unmerged commits, and if a push is rejected merge the remote tip (no force-push).
- Production (Railway) changes only with the owner's OK; secrets and private keys are never printed or committed. Auth is Ed25519 only: no shared secrets, no legacy fallbacks (a guard test enforces it).
- A black-box pentest agent (planned) gets no repo access; brief it in writing with the owner's authorisation, scope (boom.up.railway.app, own test accounts, no DoS) and where to report. Details: SESSION.md.
- `hmmly-auth` and `hmmly-keys` are our own libraries (same owner), each developed by its own dedicated agent (sessions and versions in SESSION.md). bbn is only the consumer: never edit, fork or patch them from here; send a request to the library's agent, then pin the released tag and cross-check the result independently.
- Team etiquette: message the agent who owns the thing directly, never via the owner; one self-contained message per topic (to both agents when it affects both); no "thanks"/"received" messages; tell the owner each thing once and ask each question once, then share the answer with the other agents. Details in SESSION.md.
- Styling (owner, 2026-12-02): use Bootstrap (grid, flex and spacing utilities, components) for ALL layout and styling, including centering; custom CSS only where Bootstrap has no equivalent. No inline styles (CSP). Prefer Bootstrap classes in new and touched code.
