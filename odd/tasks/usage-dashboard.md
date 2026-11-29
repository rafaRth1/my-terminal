# usage-dashboard

Objective: an "Agent usage" dashboard (overlay, Esc closes) built from the agents' own local transcripts. Branch `feat/usage-dashboard` (from ae79554). Commits only when Rafael asks; `./install.sh` after he approves. Runner: `cargo test --workspace --offline`, `cargo clippy --workspace --all-targets --offline` (pedantic, 0 warnings, `unsafe_code = forbid`, no new dependencies).

## Specs

- S1: "Puedes agregar esta funcionalidad" + reference screenshot of an "Agent usage" page: range picker (7 days / 30 days / 90 days / All, Esc closes); four cards with sparkline and change vs the previous period — INPUT TOKENS (+ "98% from cache"), OUTPUT TOKENS (+ "22.9K per turn"), TASKS (+ "2,674 turns"), AGENT TIME (+ "up to 10 at once"); TOKENS BY DAY (input bars up, output bars down, "29 of 30 days with agents · 402M/day"); WHEN THEY WORK (weekday × hour heatmap, "most active Sat 18 h"); MODELS (provider share bar "Anthropic 92% · Google 4% · OpenAI 4%", rows model / input / output / tasks, "N more"); AGENTS (rows agent / input / output / time).
- S2 (agreed in chat, assumptions): first version reads Claude Code and Codex; other agents later after research. Low RAM: transcripts are read line by line in a background thread only when the dashboard opens; only aggregates stay in memory; a per-file cache avoids re-reading unchanged files.
- S3 (user, earlier): "mi idea es en si tener una terminal que consuman meons ram" — the dashboard must not run anything while closed.

### Data definitions (S1/S2, assumptions documented for the user)

- Claude Code: every `*.jsonl` under `~/.claude/projects/` (including `subagents/`). Assistant lines (`"type":"assistant"`) carry `message.model`, `message.id`, `timestamp` (RFC 3339 UTC) and `message.usage` {`input_tokens`, `cache_creation_input_tokens`, `cache_read_input_tokens`, `output_tokens`}. The same `message.id` repeats on several lines: count each id once (last line wins). Input = input + cache_creation + cache_read; cached = cache_read. A turn = one counted assistant message. A task = a user line whose `message.content` is a string, or a list holding a `text` item and no `tool_result` item. Model names like `claude-opus-5-5` display as "Opus 5.5" (provider Anthropic); unknown names display as-is.
- Codex: every `*.jsonl` under `~/.codex/sessions/`. `turn_context` lines set the current `payload.model`. Each `event_msg` with `payload.type == "token_count"` and non-null `payload.info` is one turn: `info.last_token_usage` {`input_tokens` (includes cached), `cached_input_tokens`, `output_tokens`}. A task = `event_msg` `user_message`; files without one (newer format) count `item_completed` items of type `UserMessage` instead. Time = sum of `task_complete.duration_ms` and `turn_aborted.duration_ms`. Provider OpenAI for `gpt-*` / `o*` models.
- Agent time for Claude: per transcript, sum of gaps between consecutive timestamped lines when the gap is ≤ 5 minutes. "Up to N in one hour" (replaces "at once", see L5): max number of sessions (transcripts) with activity in the same UTC hour within the range.
- Days and hours use the local time zone; the offset is read once (e.g. `date +%z`), DST changes ignored.

## Tasks

| ID | Specs | Route | Status | Evidence |
|---|---|---|---|---|
| T1 | S1 S2 S3 | delegated (context backstop: long session) | done | `usage.rs` core: parsers, hour buckets, aggregation per range, per-file cache, scanner |
| T2 | S1 | inline | done | dashboard overlay UI + rail icon + Ctrl+Shift+U |
| T3 | S1 S3 | inline | done | headless check on Xvfb, RSS before/after opening, docs |

## Log

- L1 (2026-11-28, user): "Puedes agregar esta funcionalidad" (reference image of an Agent usage dashboard).
- L2 (2026-11-28, user, AskUserQuestion): "Commit, then dashboard (Recommended)" → pending work committed as b2214e3, cf2217e, 9730d97, ae79554; branch feat/usage-dashboard.
- L3 (2026-11-28): found 145 Claude transcripts (697 MB) and 9 Codex sessions (7 MB); formats inspected (see Data definitions).
- L4 (2026-11-28): T1 writer returned `usage.rs`; parent fixes: Codex newer-format prompts, `CACHE_VERSION` 2, hourly concurrency. T2 overlay `workspace/usage_panel.rs`, rail chart icon, Ctrl+Shift+U, palette entry "Agent usage".
- L5 (2026-11-28, Xvfb check): previous period of 0 showed "+999%" -> no badge when the baseline is 0; span overlap inflated "up to 25 at once" -> per-hour count ("up to 20 in one hour" for All); All range drew 221 invisible bars -> grouped into at most 60 bars (screenshot 16-usage-all.png).
- L6 (2026-11-28, evidence): 221 tests pass, clippy 0 warnings. Real data: All = 2.5B input (97% cache), 7.6M output, 3,263 tasks, 116 h; Codex 47.1M / 4.6 h. First scan ~0.4-1.1 s for 155 files, cached ~6 ms, cache ~134 KB. RSS 151 MB closed, 164 MB open, 164 MB after close (glibc keeps freed pages; trimming would need unsafe). README section "Uso de los agentes" added. Next: Rafael checks on his desktop, then install + commits on his OK.
- L7 (2026-11-28, user, screenshot): "Osea si genial pero mira como se mira quitaste todo el entorno" -> the dashboard covered the whole window. Now it covers only the panes area (rail, sidebar, title bar stay visible), uses the pane background 0x0a0a0a, closes when a sidebar session is clicked, and card badges wrap under the title in narrow cards. Verified on Xvfb (17/18/20 screenshots); clippy 0 warnings.
- L8 (2026-11-28, user): "Sí, funciona" — dashboard confirmed on the real desktop.
- L9 (2026-11-28, user: "Sí, haz commits"): T1 -> f1f26cf (builds alone: 147 tests pass, one expected `local_utc_offset` unused warning until the next commit); T2/T3 -> cf12616. Review assess (base ae79554, committed-only): risk medium, review_due false (under_budget). Risk: none. Installed with ./install.sh. Not pushed.
