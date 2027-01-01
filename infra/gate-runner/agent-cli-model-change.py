"""Select the existing CLI model fields whose normal readers can judge the change."""

import json
import subprocess
import sys
import tomllib


CODEX = "infra/dev/cli/codex-config.toml"
GEMINI = "infra/dev/cli/gemini-settings.json"
AGENTS = "infra/dev/cli/agents.json"
CONFIGS = (CODEX, GEMINI, AGENTS)


def git(*args):
    return subprocess.check_output(["git", *args])


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON key")
    return obj


def normalize(path, blob):
    text = blob.decode("utf-8")
    if path == CODEX:
        config = tomllib.loads(text)
        fields = [(config, "model")]
    else:
        config = json.loads(text, object_pairs_hook=unique_object)
        if path == GEMINI:
            fields = [(config["model"], "name")]
        else:
            if sorted(row["id"] for row in config) != ["agent-codex", "agent-gemini"]:
                raise ValueError("agent roster changed")
            fields = [(row, "default_model") for row in config]
    models = []
    for obj, key in fields:
        model = obj[key]
        if not isinstance(model, str) or not model.strip():
            raise ValueError("model must be a nonempty string")
        models.append(model)
        obj[key] = None
    # Compare encodings so a boolean, integer and float never compare equal.
    # The native reader tests still parse and validate the complete new files.
    return json.dumps(config, sort_keys=True, allow_nan=False), models


def model_settings_only(trunk):
    if git("status", "--porcelain", "--untracked-files=all"):
        return False
    base = git("rev-parse", "--verify", f"{trunk}^{{commit}}").decode().strip()
    if git("merge-base", base, "HEAD").decode().strip() != base:
        return False
    changes = git("diff", "--raw", "--no-renames", "-z", base, "HEAD").split(b"\0")
    if len(changes) == 1:
        return False
    for header, name in zip(changes[:-1:2], changes[1::2], strict=True):
        old_mode, new_mode, _, _, status = header.split()
        path = name.decode("utf-8")
        if (old_mode, new_mode, status) != (b":100644", b"100644", b"M") or path not in CONFIGS:
            return False
        old, old_models = normalize(path, git("show", f"{base}:{path}"))
        new, new_models = normalize(path, git("show", f"HEAD:{path}"))
        if old != new or old_models == new_models:
            return False
    return True


if __name__ == "__main__":
    try:
        if not model_settings_only(sys.argv[1]):
            sys.exit(1)
    except (IndexError, KeyError, TypeError, ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f"gate: cannot establish a model-only change: {error}", file=sys.stderr)
        sys.exit(1)
    print(*CONFIGS, sep="\n")
