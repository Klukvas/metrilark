ALTER TABLE quarantine
DELETE IN PARTITION {partition:Date}
WHERE project_id = {project:UUID} AND event_id IN {event_ids:Array(String)}
