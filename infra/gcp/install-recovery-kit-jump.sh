#!/usr/bin/env bash
# The hub account starts without any keys. A human enrolls each key
# through the protocol that binds its restrictions and fingerprint.
set -euo pipefail

account=boss-kit-jump
home=/var/lib/boss-kit-jump
shell=/usr/sbin/nologin
keys_file="$home/.ssh/authorized_keys"

fail() {
    printf 'install-recovery-kit-jump: %s\n' "$1" >&2
    exit 1
}

[[ $EUID == 0 && -x $shell ]] || fail 'requires root and an installed nologin shell'
lookup=0
entry=$(getent passwd "$account") || lookup=$?
case "$lookup" in
    0) ;;
    2)
        useradd --system --no-create-home --home-dir "$home" --shell "$shell" "$account"
        entry=$(getent passwd "$account")
        ;;
    *) fail "cannot read the passwd entry for $account (exit $lookup)" ;;
esac
IFS=: read -r name _ uid _ _ actual_home actual_shell <<< "$entry"
[[ $name == "$account" && $uid =~ ^[1-9][0-9]*$ && $actual_home == "$home" && $actual_shell == "$shell" ]] \
    || fail 'the existing account does not match the restricted jump account'
status=$(LC_ALL=C passwd -S "$account") || fail 'cannot read whether the account password is locked'
read -r name password_status _ <<< "$status"
[[ $name == "$account" && $password_status == L ]] || fail 'the existing account password is not locked'

# The account may read its public keys to authenticate, but it cannot
# replace the file or any parent directory. Preserve manually enrolled
# lines on subsequent converges.
for dir in "$home" "$home/.ssh"; do
    if [[ ! -e $dir && ! -L $dir ]]; then
        install -d -o root -g root -m 0755 -- "$dir"
    fi
    [[ ! -L $dir && -d $dir && $(stat -c '%u:%g:%a' -- "$dir") == 0:0:755 ]] \
        || fail "$dir is not a root-owned directory with mode 0755"
done
if [[ ! -e $keys_file && ! -L $keys_file ]]; then
    (umask 022; set -o noclobber; : > "$keys_file")
fi
[[ ! -L $keys_file && -f $keys_file && $(stat -c '%u:%g:%a' -- "$keys_file") == 0:0:644 ]] \
    || fail "$keys_file is not a root-owned regular file with mode 0644"
printf 'install-recovery-kit-jump: restricted account and key file ready\n'
