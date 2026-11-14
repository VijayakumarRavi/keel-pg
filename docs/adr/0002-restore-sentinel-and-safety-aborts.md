# Restore Sentinel and Safety Aborts

We use a filesystem sentinel (`.autopgbackrest_restore_in_progress`) and binary control file validation (`pg_controldata`) to distinguish between healthy databases, dirty interrupted restores, and corrupt volumes. When corrupt control files or unreadable backup repositories are detected during preflight, the operator triggers an immediate non-zero safety abort rather than initializing a fresh database, preventing catastrophic silent data loss.
