-- 3-13: store journal fields required by g(j) on quarantine (ADR-0006 §1 / §9).
-- Worker writes them on quarantine; reprocess reads them under user `reprocess`.
ALTER TABLE quarantine
  ADD COLUMN IF NOT EXISTS batch_index UInt16 DEFAULT 0,
  ADD COLUMN IF NOT EXISTS schema_version UInt8 DEFAULT 0,
  ADD COLUMN IF NOT EXISTS cleaner_version UInt16 DEFAULT 0,
  ADD COLUMN IF NOT EXISTS payload_format UInt16 DEFAULT 0,
  ADD COLUMN IF NOT EXISTS late Bool DEFAULT false,
  ADD COLUMN IF NOT EXISTS clock_skew Bool DEFAULT false,
  ADD COLUMN IF NOT EXISTS has_business_key Bool DEFAULT false,
  ADD COLUMN IF NOT EXISTS env_kind Enum8('production' = 1, 'staging' = 2) DEFAULT 'production';
