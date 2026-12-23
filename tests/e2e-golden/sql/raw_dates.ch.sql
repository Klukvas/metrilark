SELECT toString(analytic_date) AS day, max((journal_txid, journal_seq)) AS last
FROM events_raw FINAL
WHERE has({projects:Array(UUID)}, project_id)
GROUP BY analytic_date
ORDER BY analytic_date
