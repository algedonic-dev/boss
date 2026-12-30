# audit-log-check.sh: what a run of boss-audit-integrity-check said, for
# the scripts that copy the log. Source it.
#
#   audit_log_check_refusal <which log> <what not to do> <command...>
#
# runs the command and prints nothing when the log holds. Otherwise it
# prints the refusal and returns 1, so the caller stops with it.
#
# The checker's exits (boss_audit_integrity_check.rs, exit_code): 2 is
# evidence in the log itself. 3 is a log that holds beside a kept row
# count that is wrong or could not be compared, which a rebuild repairs.
# Any other failure is a check that never finished, and says nothing
# about the log. All three stop a copy; only 2 may say the chain is
# broken (backlog 599b6af5).
audit_log_check_refusal() {
    local which=$1 consequence=$2 rc=0
    shift 2
    # Its report goes to stderr: stdout is the refusal the caller keeps.
    "$@" >&2 || rc=$?
    case $rc in
        0) return 0 ;;
        2) echo "$which audit_log chain is broken — $consequence" ;;
        3) echo "$which audit_log holds; only the kept count of its rows is wrong or could not be compared — run boss-rebuild-all --only log-counts against it, then run this again" ;;
        *) echo "$which audit_log was not checked: boss-audit-integrity-check exited $rc before it had an answer; read its output above" ;;
    esac
    return 1
}
