-- 3-05 S2: same-project primary_goal_id at the DB level.
-- PostgreSQL ON DELETE SET NULL on a composite FK nulls every FK column
-- (including project.id). Keep the simple SET NULL FK from 0500 for that
-- behavior, and add UNIQUE(project_id,id) + composite FK for same-project.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

ALTER TABLE public.goal
  ADD CONSTRAINT goal_project_id_id_key UNIQUE (project_id, id);

ALTER TABLE public.project
  ADD CONSTRAINT project_primary_goal_same_project_fkey
  FOREIGN KEY (id, primary_goal_id)
  REFERENCES public.goal (project_id, id);

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
