SELECT analytic_date AS partition, groupUniqArray(toString(project_id)) AS projects
FROM {table:Identifier}
WHERE project_id IN {projects:Array(UUID)}
GROUP BY analytic_date
ORDER BY analytic_date
