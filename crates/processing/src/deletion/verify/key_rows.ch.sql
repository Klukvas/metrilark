SELECT
    ifNull((SELECT count() FROM events_raw
        WHERE project_id = {project:UUID}
          AND (arrayExists(k -> cityHash64(k) = {key_hash:UInt64}, mapKeys(properties))
            OR arrayExists(k -> cityHash64(k) = {key_hash:UInt64}, mapKeys(redacted_keys))
            OR arrayExists(k -> cityHash64(k) = {key_hash:UInt64}, removed_keys))), 0) AS events_raw,
    ifNull((SELECT count() FROM events_raw_staging
        WHERE project_id = {project:UUID}
          AND (arrayExists(k -> cityHash64(k) = {key_hash:UInt64}, mapKeys(properties))
            OR arrayExists(k -> cityHash64(k) = {key_hash:UInt64}, mapKeys(redacted_keys))
            OR arrayExists(k -> cityHash64(k) = {key_hash:UInt64}, removed_keys))), 0) AS events_raw_staging,
    ifNull((SELECT count() FROM agg_dim_daily
        WHERE project_id = {project:UUID} AND cityHash64(dimension) = {dimension_hash:UInt64}), 0) AS agg_dim_daily,
    ifNull((SELECT count() FROM diag_daily
        WHERE project_id = {project:UUID} AND cityHash64(key) = {key_hash:UInt64}), 0) AS diag_daily,
    ifNull((SELECT count() FROM quarantine
        WHERE project_id = {project:UUID} AND position(payload, {needle:String}) > 0), 0) AS quarantine
