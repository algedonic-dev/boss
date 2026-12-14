#!/usr/bin/env python3
"""Print the registration level of this host's Forgejo act runner.

Called by infra/forge/runner-registration.sh, which carries the WHY
(backlog 300aa256) and the output contract. Arguments: the Forgejo SQLite
database, and the path of the runner's `.runner` state file.

READ-ONLY. The database is opened with sqlite's `mode=ro` URI, so a missing
file is an error rather than a new empty database, and only the columns in
SAFE_COLUMNS are selected; `token_hash` and `token_salt` are refused by name
even if a later schema renames around them. From `.runner` only `uuid`,
`name` and `labels` are taken; its `token` is never referenced.

Forgejo's own reading of a runner row (models/actions/runner.go): repo_id
set is a repository runner; else owner_id set is an owner (user or org)
runner; both zero is an instance runner, offered every repository's jobs.
A row with a non-zero `deleted` is soft-deleted and is no registration.
"""

import datetime
import json
import sqlite3
import sys

SAFE_COLUMNS = ("uuid", "name", "owner_id", "repo_id", "agent_labels",
                "last_online", "deleted")
REQUIRED = ("uuid", "name", "owner_id", "repo_id")
FORBIDDEN = {"token_hash", "token_salt"}


def unanswered(why):
    print("verdict: unanswered (%s)" % why)
    return 1


def labels_text(raw):
    """A label list as `a,b`; text that is not a JSON list prints as found."""
    if raw is None or raw == "":
        return "none"
    try:
        parsed = json.loads(raw) if isinstance(raw, str) else raw
    except ValueError:
        return str(raw)
    if isinstance(parsed, list):
        return ",".join(str(x) for x in parsed) or "none"
    return str(raw)


def when(v):
    if not v:
        return "never"
    return datetime.datetime.fromtimestamp(int(v), datetime.timezone.utc).strftime(
        "%Y-%m-%dT%H:%M:%SZ")


def read_state_file(path):
    """(uuid, name, labels, None) or (None, None, None, why)."""
    try:
        with open(path, "r", encoding="utf-8") as fh:
            state = json.load(fh)
    except FileNotFoundError:
        return None, None, None, "no runner state file at %s" % path
    except (OSError, ValueError) as e:
        return None, None, None, "runner state file %s could not be read as JSON: %s" % (
            path, type(e).__name__)
    if not isinstance(state, dict):
        return None, None, None, "runner state file %s is not a JSON object" % path
    uuid = state.get("uuid")
    if not isinstance(uuid, str) or not uuid:
        return None, None, None, "runner state file %s names no uuid" % path
    return uuid, state.get("name"), state.get("labels"), None


def scope_of(con, row):
    """('repository', 'repository=<owner>/<name>') and the like."""
    repo_id = row["repo_id"] or 0
    owner_id = row["owner_id"] or 0
    if repo_id:
        r = con.execute(
            "SELECT owner_name, name FROM repository WHERE id = ?", (repo_id,)
        ).fetchone()
        target = "%s/%s" % (r["owner_name"], r["name"]) if r else "#%d(no repository row)" % repo_id
        return "repository", "repository=%s" % target
    if owner_id:
        u = con.execute("SELECT name FROM user WHERE id = ?", (owner_id,)).fetchone()
        target = u["name"] if u else "#%d(no user row)" % owner_id
        return "owner", "owner=%s" % target
    return "instance", ""


def main(argv):
    if len(argv) != 3:
        print("runner-registration.py: REFUSED — usage: <forgejo db> <.runner path>",
              file=sys.stderr)
        return 78
    db_path, state_path = argv[1], argv[2]
    print("runner-registration: reading %s read-only, and %s for the runner's "
          "uuid, name and labels (never its token)" % (db_path, state_path))

    local_uuid, local_name, local_labels, state_why = read_state_file(state_path)
    if state_why is None:
        print("local: uuid=%s name=%s labels=%s file=%s" % (
            local_uuid, local_name, labels_text(local_labels), state_path))
    else:
        print("local: NOT READ (%s)" % state_why)

    try:
        con = sqlite3.connect("file:%s?mode=ro" % db_path, uri=True)
        con.row_factory = sqlite3.Row
        have = {r["name"] for r in con.execute("PRAGMA table_info(action_runner)")}
        if not have:
            return unanswered("%s has no action_runner table" % db_path)
        missing = [c for c in REQUIRED if c not in have]
        if missing:
            return unanswered("%s action_runner lacks %s" % (db_path, ",".join(missing)))
        cols = [c for c in SAFE_COLUMNS if c in have and c not in FORBIDDEN]
        live = "WHERE COALESCE(deleted, 0) = 0" if "deleted" in have else ""
        rows = con.execute(
            "SELECT %s FROM action_runner %s ORDER BY id" % (", ".join(cols), live)
        ).fetchall()
        lines = []
        verdict = None
        for row in rows:
            level, target = scope_of(con, row)
            is_local = local_uuid is not None and row["uuid"] == local_uuid
            lines.append("runner: name=%s uuid=%s level=%s%s labels=%s last_online=%s%s" % (
                row["name"], row["uuid"], level, " " + target if target else "",
                labels_text(row["agent_labels"] if "agent_labels" in cols else None),
                when(row["last_online"] if "last_online" in cols else None),
                " local" if is_local else ""))
            if is_local:
                verdict = "verdict: level=%s%s runner=%s uuid=%s" % (
                    level, " " + target if target else "", row["name"], row["uuid"])
    except sqlite3.Error as e:
        return unanswered("%s could not be read: %s" % (db_path, e))

    print("live runners: %d" % len(lines))
    for line in lines:
        print(line)
    if state_why is not None:
        return unanswered("%s, so which row is this host's runner is not known" % state_why)
    if verdict is None:
        return unanswered("no live action_runner row has uuid %s, the uuid %s names" % (
            local_uuid, state_path))
    print(verdict)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
