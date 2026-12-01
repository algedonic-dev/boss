INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('rules.rule.published', 'jobs', 'An operating rule version went live with its prior active version, field diff, reason and recorded actor. A revert records the historical source version in reverted_from and still advances the lineage.', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
