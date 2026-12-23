-- ch-lint: allow-no-project: restore drill, admin credentials: samples days of every project above its floor
SELECT
  project_id,
  environment_id,
  analytic_date
FROM metrilark.events_raw
WHERE analytic_date <= toDate({last_closed:String})
  AND analytic_date >= if(
    has({floor_projects:Array(UUID)}, project_id),
    toDate(arrayElement({floor_dates:Array(String)}, indexOf({floor_projects:Array(UUID)}, project_id))),
    toDate(0))
GROUP BY project_id, environment_id, analytic_date
ORDER BY
  cityHash64(toString(project_id), toString(environment_id), toString(analytic_date), {seed:String}),
  project_id, environment_id, analytic_date
LIMIT {limit:UInt64}
