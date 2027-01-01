-- A model Claude runs have been recorded on since 2026-12-24 gets a
-- rate-card row of its own (backlog 53182cf5).
--
-- WHAT WAS MEASURED, 2026-12-31. In the seven days before, 241 runs were
-- recorded on `opus-5-6` with their token counts and no price, because no
-- row names that model and matching is exact (20260910030644).
--
-- WHERE THE NUMBERS CAME FROM. Anthropic's pricing page,
-- https://platform.claude.com/docs/en/about-claude/pricing, read
-- 2026-12-31, row "Claude Opus 5.6":
--
--   base input $4 / MTok        5m cache writes $5 / MTok
--   1h cache writes $8 / MTok   cache hits and refreshes $0.20 / MTok
--   output $20 / MTok
--
-- The page's footnote prices a cache hit on this model at 0.05x the base
-- input, and its long-context section puts the whole 1M window at the
-- standard price, so `[1m]` carries the same rates in a row of its own, as
-- `opus-5-5[1m]` does. The one-hour write is stated with its source: a run
-- with such writes has no price without it. None of the 132 runs read on
-- 2026-12-31 had any.
--
-- Runs already recorded keep what was recorded for them.
INSERT INTO agent_rate_card (model, input_usd_micros_per_mtok, output_usd_micros_per_mtok, cache_read_usd_micros_per_mtok, cache_write_usd_micros_per_mtok, cache_write_1h_usd_micros_per_mtok, cache_write_1h_rate_source, cache_write_1h_rate_observed_on, note) VALUES
  ('opus-5-6',      4000000, 20000000, 200000, 5000000, 8000000, 'https://platform.claude.com/docs/en/about-claude/pricing', '2026-12-31', 'Claude Opus 5.6 — $4.00 in / $20.00 out / $0.20 cache read (0.05x) / $5.00 5m and $8.00 1h cache write per MTok (platform.claude.com/docs/en/about-claude/pricing, read 2026-12-31; backlog 53182cf5)'),
  ('opus-5-6[1m]',  4000000, 20000000, 200000, 5000000, 8000000, 'https://platform.claude.com/docs/en/about-claude/pricing', '2026-12-31', 'Claude Opus 5.6, 1M context — same rate as opus-5-6 (1M context at standard pricing, same page, read 2026-12-31)')
ON CONFLICT (model) DO NOTHING;
