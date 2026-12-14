# Sourced only by publish-image.sh AFTER its existing root/forge/source/store
# guards and shared native/registry ports. Never a converge or activation hook.
[ "${MODE:-}" = publish-managed-issuer ] || { echo 'managed-issuer: owning publisher required' >&2; exit 78; }
forge_need REGISTRY
install -d -m 0700 "$stage/boss" "$stage/output" "$STORE/managed-issuer"
/usr/bin/python3 -I "$HERE/image-witness.py" trusted-path "$STORE/managed-issuer"
# Copy the already qualified, same-source agent's PUBLIC software originals.
# Its private runtime/enrollment store is never an input to image publication.
/usr/bin/python3 -I "$HERE/image-witness.py" status "$STORE/$SHA" > "$stage/agent-input.json"
cp -a -- "$STORE/$SHA/agent/." "$stage/agent/"
AGENT_PIN=$(/usr/bin/python3 -I "$HERE/managed-issuer-witness.py" agent-pin "$stage" --source "$SOURCE" --generation "$SHA")
# Reuse the complete registry verifier, including platform/config/layer hashes.
# This input is the named BOSS source artifact, not the current deployment tag.
TOOLCHAIN="$REGISTRY:$SHA"
fetch_image "$REGISTRY" "$SHA" "$stage/boss"
printf '%s\n' "$REGISTRY" > "$stage/boss/repository"
BOSS_PIN="$REGISTRY@$(cat "$stage/boss/digest")"
raw="$stage/output"
native build no build --progress=plain --platform linux/amd64 --file "$stage/context/infra/agent/Dockerfile.managed-issuer" --build-arg "AGENT_IMAGE=$AGENT_PIN" --build-arg "BOSS_RUNTIME_IMAGE=$BOSS_PIN" --build-arg "CODEX_REQUIRED_VERSION=$VERSION" --label "org.opencontainers.image.revision=$SHA" --tag "$IMAGE_REPO:$SHA" "$stage/context"
native build-inspect no image inspect "$IMAGE_REPO:$SHA"
native push yes push "$IMAGE_REPO:$SHA"
fetch_image "$IMAGE_REPO" "$SHA" "$raw"
PIN="$IMAGE_REPO@$(cat "$raw/digest")"
native pull yes pull "$PIN"
native inspect no image inspect "$PIN"
# The image runs no login or application code. Read public software through a
# bounded, link-refusing archive reader; preserve the full native stream first.
native runtime no run --rm --network none --read-only --cap-drop ALL --security-opt no-new-privileges --user 65534:1500 --entrypoint /bin/tar "$PIN" -c -C /opt/boss-managed-issuer .
/usr/bin/python3 -I "$HERE/managed-issuer-witness.py" publish "$stage" --source "$SOURCE" --generation "$SHA" --repository "$IMAGE_REPO"
mv -T -- "$stage" "$TARGET"
stage="$TARGET"
/usr/bin/python3 -I "$HERE/managed-issuer-witness.py" status "$TARGET" --source "$SOURCE"
