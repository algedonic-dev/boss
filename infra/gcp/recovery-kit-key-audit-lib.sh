# Position 3 of 0697c8fe, narrowed by David's 39bae465 Q3. Sourced
# by audit-deposit-keys.sh so both readers use the same SSH parser.
recovery_unknown() {
    printf 'recovery-kit-key-audit: UNVERIFIED — %s\n' "$1" >&2
    exit 2
}

# One row per record. A record that admits no line, whatever its status and
# whatever was typed into it, never stops the audit: anyone may file one, so
# an audit it could stop is one anyone could switch off. Its key is null
# when it holds none that can be read. A record that does admit a line is
# read whole or the audit is UNVERIFIED.
recovery_rows() {
    jq_doc_file "$RECOVERY_REGISTRY" &&
        jq -cers --arg signer "$RECOVERY_SIGNER" '
        def text: type == "string" and length > 0 and length < 4096 and (test("[[:cntrl:]]") | not);
        def step($slug): [.steps[] | select(.spec_slug == $slug)] |
            if length == 1 then .[0] else {} end;
        if length == 1 and (.[0] | type == "array" and length <= 32)
        then .[0] else error("registry bound or shape") end |
        if all(.[]; .kind == "admit-a-tunnel-machine-key" and
            (.id | type == "string" and test("^[0-9a-f-]{36}$")) and
            (.status | IN("draft","open","closed","cancelled")) and (.steps | type == "array"))
            and ([.[].id] | unique | length) == length
        then . else error("registry record shape") end |
        map(. as $job | step("propose") as $p | step("render") as $r |
            step("enroll") as $e | step("retire") as $t |
            ($p.metadata.public_key? // null) as $typed |
            if $job.status == "open" and $t.status != null and $t.status != "completed" and
                $p.status == "completed" and $r.status == "completed" and
                $e.status == "completed" and $e.metadata.decision == "approved" and
                any($e.sign_offs[]?; .authority_id == $signer and
                    .role == "platform-admin" and .assurance == "presence" and
                    .voided_at == null and .voided_by_event == null and
                    (.presence_nonce | text) and (.shape_hash | text))
            then
                if ($typed | text) and
                    all(["fingerprint","hub_authorized_keys_line","forge_authorized_keys_line"][];
                        . as $field | ($r.metadata[$field] | text) and
                        $r.metadata[$field] == $e.metadata[$field])
                then {id, key: $typed, fingerprint: $r.metadata.fingerprint,
                      hub: $r.metadata.hub_authorized_keys_line,
                      forge: $r.metadata.forge_authorized_keys_line}
                else error("signed entries disagree with render") end
            elif $p.status != "completed" and $typed == null then empty
            else {id, key: ($typed | if type == "string"
                then gsub("^\\s+|\\s+$"; "") else . end | if text then . else null end)}
            end)
    ' "$RECOVERY_REGISTRY"
}

recovery_file_status() {
    local parent
    if [ -e "$1" ] || [ -L "$1" ]; then
        [ -f "$1" ] && [ -r "$1" ] || return 2
        return 0
    fi
    parent="${1%/*}"
    while [ ! -e "${parent:-/}" ] && [ ! -L "${parent:-/}" ]; do
        parent="${parent%/*}"
    done
    [ -d "${parent:-/}" ] && [ -x "${parent:-/}" ] || return 2
    return 1
}

audit_recovery_keys() {
    local rows row id key fp hub forge expected file n line t rc stamp size digest picked
    local recorded=0 ignored=0
    local -a findings=() unread=()
    local -A known=() signed=() seen=() present=() differs=()
    local -A fingerprints=() occurrences=()
    local reader='/usr/local/libexec/boss/recovery-kit-read'
    local forge_opts='command="set -f; exec sudo -n /usr/local/libexec/boss/recovery-kit-read $SSH_ORIGINAL_COMMAND",restrict'
    local hub_shape='^restrict,port-forwarding,permitopen="[A-Za-z0-9.-]+:22",from="[0-9.]+/[0-9]+",command="/bin/false"$'
    local forge_from=',from="[0-9.]+"$'

    [ "$NPREPARED" = 0 ] && [ "$REQUIRE_RECORDED" = 0 ] && [ "$#" -le 16 ] \
        || recovery_unknown 'unexpected deposit arguments or too many key files'
    [ "$AKC" = none ] || recovery_unknown 'sshd may serve keys from an unread command'
    size="$(stat -Lc %s -- "$RECOVERY_REGISTRY" 2>/dev/null)" \
        || recovery_unknown 'admission registry could not be read'
    [ "$size" -le 2097152 ] || recovery_unknown 'admission registry exceeds the read bound'
    rows="$(recovery_rows 2>/dev/null)" \
        || recovery_unknown 'admission registry is incomplete, inconsistent, or exceeds the record bound'
    while IFS= read -r row; do
        id="$(jq -r .id <<<"$row")"
        key="$(jq -r '.key // empty' <<<"$row")"
        hub="$(jq -r '.hub // empty' <<<"$row")"
        if [ -z "$key" ] || ! keyfp "$key"; then
            [ -z "$hub" ] || recovery_unknown 'the key of a signed admission cannot be parsed'
            # sshd reads no key in it either, so no line can carry it.
            unread+=("$id")
            continue
        fi
        fp="$K_FP"
        [[ $fp =~ ^SHA256:[A-Za-z0-9+/]+$ ]] || recovery_unknown 'key parser output is unreadable'
        known[$fp]=1
        fingerprints[$id]="$fp"
        [ -n "$hub" ] || continue
        forge="$(jq -r .forge <<<"$row")"
        [ "$(jq -r .fingerprint <<<"$row")" = "$fp" ] \
            || recovery_unknown 'signed fingerprint differs from the recorded proposal'
        parse_line "$hub" && [ "$P_FP" = "$fp" ] && [[ $P_OPTS =~ $hub_shape ]] \
            || recovery_unknown 'signed hub line does not carry the restricted proposed key'
        parse_line "$forge" && [ "$P_FP" = "$fp" ] &&
            { [ "$P_OPTS" = "$forge_opts" ] || [[ $P_OPTS =~ ^"$forge_opts"$forge_from ]]; } \
            || recovery_unknown 'signed forge line does not carry the restricted proposed key'
        [ -z "${signed[$fp]+set}" ] || recovery_unknown 'two active admissions name the same key'
        if [ "$RECOVERY_HOST" = hub ]; then expected="$hub"; else expected="$forge"; fi
        signed[$fp]="$expected"
    done < <(jq -c '.[]' <<<"$rows")

    for file in "$@"; do
        rc=0
        recovery_file_status "$file" || rc=$?
        [ "$rc" -ne 2 ] || recovery_unknown 'an authorization file is unreadable'
        [ "$rc" -ne 1 ] || continue
        stamp="$(stat -Lc '%d:%i:%s:%y:%z' -- "$file")" || recovery_unknown 'authorization file identity is unreadable'
        size="$(stat -Lc '%s' -- "$file")" || recovery_unknown 'authorization file size is unreadable'
        [ "$size" -le 131072 ] || recovery_unknown 'authorization file exceeds the read bound'
        size="$(tr -d '\000' <"$file" | wc -c)" || recovery_unknown 'authorization file could not be read'
        [ "$size" -eq "$(stat -Lc '%s' -- "$file")" ] || recovery_unknown 'authorization file contains NUL or changed'
        n=0
        while IFS= read -r line || [ -n "$line" ]; do
            n=$((n + 1))
            [ "$n" -le 512 ] && [ "${#line}" -le 8192 ] \
                || recovery_unknown 'authorization lines exceed the read bound'
            t="${line#"${line%%[![:blank:]]*}"}"
            [ -n "${t//[$SKIPPED]/}" ] && [ "${t:0:1}" != '#' ] || continue
            rc=0
            parse_line "$t" || rc=$?
            if [ "$rc" -eq 1 ]; then
                [ "$RECOVERY_HOST" = forge ] && [[ $t != *recovery-kit-read* ]] && continue
                recovery_unknown 'a key in the recovery scope cannot be parsed'
            fi
            [ "$rc" -eq 0 ] || recovery_unknown 'the SSH line and key parsers disagree'
            fp="$P_FP"
            [[ $fp =~ ^SHA256:[A-Za-z0-9+/]+$ ]] || recovery_unknown 'key parser output is unreadable'
            split_opts
            if [ "$RECOVERY_HOST" = forge ] && [ -z "${known[$fp]+set}" ] \
                && [[ $OPT_CMD != *"$reader"* && $OPT_CMD != *recovery-kit-read* ]]; then
                ignored=$((ignored + 1))
                continue
            fi
            recorded=$((recorded + 1))
            seen[$fp]=1
            if [ "${signed[$fp]-}" = "$line" ]; then
                present[$fp]=1
                continue
            fi
            differs[$fp]=1
            [ "${#findings[@]}" -lt 24 ] || recovery_unknown 'too many findings to record whole'
            digest="$(printf '%s\n%s' "$file" "$line" | sha256sum)" \
                || recovery_unknown 'finding identity could not be computed'
            digest="${digest%% *}"
            occurrences[$digest]=$((${occurrences[$digest]:-0} + 1))
            picked="$(shown "$file")"
            findings+=("$digest-${occurrences[$digest]} — $RECOVERY_HOST $picked line $n carries key $fp without an exact active signed entry")
        done <"$file" || recovery_unknown 'authorization file could not be read'
        [ "$stamp" = "$(stat -Lc '%d:%i:%s:%y:%z' -- "$file")" ] \
            || recovery_unknown 'authorization file changed during the audit'
    done

    # Emit nothing consumable by the filing rule or the human approval
    # until the complete registry and all configured files were read.
    for row in "${findings[@]}"; do printf 'RECOVERY-FINDING %s\n' "$row"; done
    for id in "${unread[@]}"; do printf 'RECOVERY-UNREAD %s\n' "$id"; done
    while IFS= read -r id; do
        fp="${fingerprints[$id]-}"
        [ -n "$fp" ] || continue
        if [ -z "${seen[$fp]+set}" ]; then
            printf 'RECOVERY-ABSENT %s %s\n' "$id" "$fp"
        elif [ -n "${present[$fp]+set}" ] && [ -z "${differs[$fp]+set}" ]; then
            printf 'RECOVERY-PRESENT %s %s\n' "$id" "$fp"
        fi
    done < <(jq -r '.[].id' <<<"$rows")
    printf 'recovery-kit-key-audit: complete %s — scoped lines: %d; ordinary login lines ignored: %d; findings: %d\n' \
        "$RECOVERY_HOST" "$recorded" "$ignored" "${#findings[@]}"
    [ "${#findings[@]}" -eq 0 ]
}
