SELECT toDate(accepted_at) AS partition, groupUniqArray(toString(project_id)) AS projects
FROM quarantine
WHERE project_id IN {projects:Array(UUID)}
GROUP BY partition
ORDER BY partition
