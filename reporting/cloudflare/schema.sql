-- The two independent sources never replace each other's counters.
CREATE TABLE IF NOT EXISTS activity (
  period TEXT NOT NULL CHECK (period IN ('day','week','month')),
  starts TEXT NOT NULL,
  installations INTEGER NOT NULL CHECK (installations >= 0),
  PRIMARY KEY(period,starts)
);
CREATE TABLE IF NOT EXISTS sites_history (
  period TEXT NOT NULL CHECK (period IN ('day','week','month')),
  starts TEXT NOT NULL,
  installations INTEGER NOT NULL CHECK (installations >= 0),
  PRIMARY KEY(period,starts)
);
CREATE VIEW IF NOT EXISTS combined_activity AS
SELECT period, starts, sum(installations) AS installations
FROM (
  SELECT period, starts, installations FROM activity
  UNION ALL
  SELECT period, starts, installations FROM sites_history
)
GROUP BY period, starts;
