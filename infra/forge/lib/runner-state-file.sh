# runner-state-file.sh — where this host's Forgejo act runner keeps its
# registration state file, `.runner`. Sourced; the ONE derivation both
# readers of that file use (CLAUDE.md §9a):
#
#   recovery-kit.sh          copies the file into the recovery kit, so a
#                            rebuilt host re-attaches as the SAME runner
#                            rather than registering a new one;
#   runner-registration.sh   reads its uuid, name and labels — never its
#                            token — to find this host's row in Forgejo's
#                            database and print the level it is
#                            registered at (backlog 300aa256).
#
# The runner writes `.runner` into its working directory, so the path is
# the unit's WorkingDirectory; with none set, systemd starts a system
# unit in /, whatever its User. systemd.exec uses the User's home only
# for `WorkingDirectory=~`, which this function does not expand: such a
# unit gets a path naming `~`, which each caller then reports as absent,
# by path. Until 2026-12-06 this lived inline in recovery-kit.sh's
# runner_registration(), and that copy looked up the User's home for an
# unset WorkingDirectory, which systemd never does (review 1dccc3b4,
# N1). The second reader is why it moved, and the pin
# runner_registration_sh.rs::the_state_file_path_is_derived_once holds
# infra/forge to this one copy.

# runner_state_file <unit> — prints the path of `.runner`. It
# does not say whether the file exists or is readable; each caller judges
# that for itself and names the path when it is not.
runner_state_file() {
    local unit="$1" wd
    wd="$(systemctl show -p WorkingDirectory --value "$unit" 2>/dev/null)"
    [ -n "$wd" ] || wd="/"
    printf '%s/.runner\n' "${wd%/}"
}
