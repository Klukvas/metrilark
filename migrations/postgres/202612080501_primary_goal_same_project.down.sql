-- 3-05 S2: drop same-project primary_goal composite FK and unique.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

ALTER TABLE public.project
  DROP CONSTRAINT IF EXISTS project_primary_goal_same_project_fkey;

ALTER TABLE public.goal
  DROP CONSTRAINT IF EXISTS goal_project_id_id_key;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
