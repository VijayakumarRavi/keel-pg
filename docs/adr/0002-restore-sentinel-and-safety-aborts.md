# Restore Sentinel and Safety Aborts

We use pgBackRest’s restore manifest (`backup.manifest`) or a legacy Keel sentinel (`.keel_restore_in_progress`) and binary control file validation (`pg_controldata`) to distinguish between healthy databases, dirty interrupted restores, and corrupt volumes. When unexplained corrupt control files or unreadable backup repositories are detected during preflight, the operator triggers an immediate non-zero safety abort rather than initializing a fresh database, preventing catastrophic silent data loss.
