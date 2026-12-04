-- source: crates/drivers/odbc/tests/jobs.rs
-- line 382
CREATE SCHEDULED QUERY dbine_test_jobs_hive CRON '0 0 3 * * ? *' ENABLED DEFINED AS SELECT 1;
-- line 383
DROP SCHEDULED QUERY dbine_test_jobs_hive;

-- source: crates/drivers/odbc/tests/scheduler.rs
-- line 361
DROP SCHEDULED QUERY dbine_test_sched_hive;
