SELECT analytic_date AS partition, groupUniqArray(toString(project_id)) AS projects
FROM {table:Identifier}
WHERE project_id IN {projects:Array(UUID)}
  AND analytic_date < {below:Date}
  AND analytic_date < arrayElement({floors:Array(Date)}, indexOf({projects:Array(UUID)}, project_id))
GROUP BY analytic_date
ORDER BY analytic_date
