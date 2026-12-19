# Project rules

- Never change the app version in `Cargo.toml`.
- Use English for committed repository content and commit messages. `README_vn.md` and Vietnamese UI strings are the only committed exceptions; English remains the primary language for docs and code.
- `README_vn.md` is the full Vietnamese translation of `README.md`; update both together when user-facing behavior changes.
- Vietnamese is welcome in issues and pull requests, with full diacritics.
- Be concise and complete; no long examples, filler, or redundant explanations.
- Do not repeat existing information; edit or remove before adding.
- Prefer scripts and automation over long AI-dependent rules.
- Run `.\scripts\check.ps1` before committing Rust changes; run the checks in `site/README.md` before committing site changes. CI runs both and validates workflow and release policies.

## Agent skills

### Issue tracker

Issues are tracked on GitHub Issues. See `docs/agents/issue-tracker.md`.

### Triage labels

Default triage label vocabulary is used. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout: `GLOSSARY.md` at the repo root and `docs/adr/`. See `docs/agents/domain.md`.
