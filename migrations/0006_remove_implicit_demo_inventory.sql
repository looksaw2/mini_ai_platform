-- Earlier installs supplied two example workers. Retire those rows only when
-- there are no tasks, no configured simulation binding and no inventory edits.
SELECT id FROM scheduler_guard WHERE id = 1 FOR UPDATE;

DELETE FROM nodes
WHERE NOT EXISTS (SELECT 1 FROM simulation_inventory_binding)
  AND NOT EXISTS (SELECT 1 FROM tasks)
  AND (SELECT count(*) FROM nodes) = 2
  AND EXISTS (SELECT 1 FROM nodes WHERE id = 'node-a' AND capacity = 4 AND active)
  AND EXISTS (SELECT 1 FROM nodes WHERE id = 'node-b' AND capacity = 2 AND active);
