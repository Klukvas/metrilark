SELECT toDate(inserted_at) AS partition, groupUniqArray(toString(project_id)) AS projects
FROM dirty_days
WHERE project_id IN {projects:Array(UUID)}
GROUP BY partition
ORDER BY partition
