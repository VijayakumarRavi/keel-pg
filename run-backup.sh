#!/bin/bash
set -Eeuo pipefail

TYPE="${1:-incr}"
INSTANCE_NAME="${INSTANCE_NAME:-postgres}"

log_message() {
    echo "[$(date +'%Y-%m-%d %H:%M:%S')] [BACKUP] $1" >&2
}

format_bytes() {
    local bytes=$1
    if [ -z "$bytes" ] || [ "$bytes" = "null" ]; then
        echo "0 B"
        return
    fi
    if [ "$bytes" -lt 1024 ]; then
        echo "${bytes} B"
    elif [ "$bytes" -lt 1048576 ]; then
        echo "$(( bytes / 1024 )) KB"
    elif [ "$bytes" -lt 1073741824 ]; then
        echo "$(( bytes / 1048576 )) MB"
    else
        echo "$(( bytes / 1073741824 )) GB"
    fi
}

run_as_pg() {
    if [ "$(id -u)" = "0" ]; then
        gosu "$PGUSER" "$@"
    else
        "$@"
    fi
}

log_message "Triggering pgBackRest backup (type: $TYPE)..."
START_TIME=$(date +%s)
LOG_FILE=$(mktemp)

# Run the backup and capture output to log file
if run_as_pg pgbackrest --stanza=production --type="$TYPE" backup > "$LOG_FILE" 2>&1; then
    # Output to stdout so it still shows in container logs
    cat "$LOG_FILE"
    
    END_TIME=$(date +%s)
    DURATION=$((END_TIME - START_TIME))
    
    # Fetch latest backup info
    INFO_JSON=$(run_as_pg pgbackrest --stanza=production info --output=json 2>/dev/null || echo "[]")
    
    TOTAL_BACKUPS=$(echo "$INFO_JSON" | jq -r '.[0].backup | length // 0')
    LATEST_BACKUP=$(echo "$INFO_JSON" | jq -r '.[0].backup[-1] // empty')
    
    if [ -n "$LATEST_BACKUP" ]; then
        BACKUP_NAME=$(echo "$LATEST_BACKUP" | jq -r '.label // "Unknown"')
        BACKUP_SIZE=$(echo "$LATEST_BACKUP" | jq -r '.info.repository.size // 0')
        FORMATTED_SIZE=$(format_bytes "$BACKUP_SIZE")
    else
        BACKUP_NAME="Unknown"
        FORMATTED_SIZE="Unknown"
    fi
    
    TITLE="✅ [${INSTANCE_NAME}] PostgreSQL Backup Successful"
    MESSAGE="Type: ${TYPE}
Size: ${FORMATTED_SIZE}
Duration: ${DURATION}s
Archive: ${BACKUP_NAME}
Total Backups: ${TOTAL_BACKUPS}"

    log_message "Backup successful. Size: $FORMATTED_SIZE, Duration: ${DURATION}s"
    if [ -n "${NOTIFICATION_URL:-}" ]; then
        shoutrrr send --url "$NOTIFICATION_URL" --title "$TITLE" --message "$MESSAGE" >/dev/null 2>&1 || true
    fi
else
    # Output to stdout so it still shows in container logs
    cat "$LOG_FILE"
    
    END_TIME=$(date +%s)
    DURATION=$((END_TIME - START_TIME))
    
    FAILED_LOGS=$(tail -n 15 "$LOG_FILE")
    
    TITLE="🚨 [${INSTANCE_NAME}] PostgreSQL Backup FAILED!"
    MESSAGE="Type: ${TYPE}
Duration: ${DURATION}s

Logs:
${FAILED_LOGS}"

    log_message "Backup failed after ${DURATION}s!"
    if [ -n "${NOTIFICATION_URL:-}" ]; then
        shoutrrr send --url "$NOTIFICATION_URL" --title "$TITLE" --message "$MESSAGE" >/dev/null 2>&1 || true
    fi
    rm -f "$LOG_FILE"
    exit 1
fi
rm -f "$LOG_FILE"
