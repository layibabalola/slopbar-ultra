# Contributor workflow

`main` is the single release branch and should always carry the latest validated code.

After validating and testing code changes:
1. Commit the changes on the work branch and push it to `origin`.
2. Merge the work branch cleanly into `main` (no force-push), re-run affected tests if conflict resolution touched code, push `main` to `origin`, and verify `origin/main` points to the committed SHA.
3. Do not force-push.

Keep local account data, monitoring credentials, diagnostic reports and rollback
backups outside the repository. Test fixtures must use synthetic identities.
