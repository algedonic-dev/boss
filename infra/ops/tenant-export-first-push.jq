# Content check for design 77e36e73 Q3. The runner's general effect matcher
# also records idle exports and branches observed without a push. Only the
# unsuffixed first-push line can bind an export result to this merge plan.
# A caller must separately authenticate the execution and verify the review
# and passkey on the exact plan bytes. This filter reads neither.
def tenant_export_first_push_matches($plan; $effect):
    if ($plan | type) != "string" or ($effect | type) != "string" then false
    else
        # Read the renderer's bounded header. Commit messages and check output
        # in the body can contain its field names without being plan fields.
        (($plan[:2048] | capture(
            "\\Aplan: merge-tenant-main\n"
            + "instance: (?<instance>[a-z][a-z0-9-]{0,30})\n"
            + "tenant repo: (?<repo>[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)\n"
            + "lands on: refs/heads/[^\r\n]+\n"
            + "main now: [0-9a-f]{40}([0-9a-f]{24})?\n"
            + "merge branch: (?<branch>export/(?<export_instance>[a-z][a-z0-9-]{0,30})/[0-9a-f]{12})\n"
            + "lands as: (?<commit>[0-9a-f]{40}([0-9a-f]{24})?)\n"
            + "tree: [0-9a-f]{40}([0-9a-f]{24})?\n\n"
        )) as $header
        | $header.instance == $header.export_instance
          and ($effect | length) < 2000
          and $effect == "export-tenant: \($header.repo) \($header.branch) is \($header.commit)")
        // false
    end;
