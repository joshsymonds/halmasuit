# Halmasuit technical previews

The public source and signed prerelease live in `joshsymonds/halmasuit`.
The separate `joshsymonds/halmasuit.dev` repository holds the static site
and media releases. Production is the `halmasuit` Cloudflare Worker at
<https://halmasuit.dev/>. Keep the website repository private. Publishing
the site exposes the contents of its `site/` directory.

## Prepare

1. Review both remotes and outstanding changes. Identify the exact commits,
   release tag, release notes, media and intended publication targets.
   Confirm authority for each write. A source release does not imply AUR
   submission, social announcements or a system upgrade on any machine.
2. From the compositor checkout run `nix develop -c just check`, then
   `nix develop -c just test-vm` once for the integrated change. Keep
   `login-flash` and the frame continuity assertions intact. Record all
   failures and any targeted reruns on the same revision. Run the two
   backdrop validations with the built creator package. Record the GPU,
   driver and screen layout for hardware claims.
3. Restore site media with `just media` on a fresh checkout. For new
   media, keep raw material private. Review edits for personal information
   and identify simulations, cuts and VM footage. Check the SHA-256
   manifest and verify the chapter links. Run `just check`, `just browser`
   and `just gallery-media` as described in the site README.

## Publish and verify

- Pushing compositor main triggers `.github/workflows/ci.yml`. Inspect
  the run for that exact commit. A green build does not establish GPU
  compatibility or continuous physical scanout.
- Use a signed annotated tag on the tested commit, verify it locally,
  then push it explicitly. Use `gh release create --verify-tag --prerelease`
  with the reviewed notes. Read back the remote tag's peeled commit and
  `gh release view`. A preview tag is immutable. Use a new tag for fixes.
- Publish new films in a versioned media release in the site repo. Verify
  hashes after downloading into a fresh directory. Push the site commit
  and deploy the tested static directory using its Wrangler configuration.
  Check HTTPS, the gallery, a film byte range, chapter playback, install
  instructions and public source links. Record the Worker version ID.
- If a command loses its response, check the remote ref, release assets
  or `wrangler deployments list` before retrying. Never overwrite a
  conflicting tag, asset or remote history. Keep previous media available.

## Recovery

Roll back a bad site deploy to a verified earlier Worker version with
`wrangler rollback <version-id>`. For a first deployment, prepare and
verify a corrected build. Mark a broken prerelease clearly in the release
notes, then issue a corrected signed tag. For local NixOS recovery see
[the guide](../design/getting-started.md#roll-back). For suspected
security issues use [private reporting](../SECURITY.md).
