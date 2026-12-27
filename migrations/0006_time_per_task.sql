-- Time spent per task.

-- The part of the current session that is in the log already: it was spent on
-- another task, before this one was chosen.
ALTER TABLE focus_timer ADD COLUMN logged_ms INTEGER NOT NULL DEFAULT 0;

-- Every card adds up its time: from the index alone.
DROP INDEX focus_log_task;
CREATE INDEX focus_log_task ON focus_log(task_id, finished, seconds);
