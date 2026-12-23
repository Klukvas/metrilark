INSERT INTO diag_purge (organization_id, project_id, environment_id, generation, analytic_date, kind, value, at)
SELECT {organization:UUID}, {project:UUID}, {environment:UUID}, {generation:UInt64}, {analytic_date:Date}, {kind:String}, {value:UInt64}, now()
