# Publishing a release

Nothing is published: no release, tag, package or image. Everything up to that point is automatic and tried; the last step belongs
to the owner of the repository, because it needs their accounts and mostly cannot be taken back.

## What there is

The workflow **release** (Actions → release → Run workflow; `gh workflow run release`) is started by hand only. It has no right to
write to the repository or a registry. It makes these artifacts of the run, which GitHub deletes after 14 days:

| Artifact | Contents |
| --- | --- |
| `release` | Archives for macOS and Linux, each for arm64 and x86_64; a bill of materials (CycloneDX) for each; `SHA256SUMS`; `install.sh`; the Homebrew formula `stewpot.rb` |
| `packages` | The npm package, the Python wheel and source, and the crates `stewpot`, `stewpot-core`, `stewpot-media`, `stewpot-policy`, `stewpot-protocol` |
| `image-amd64`, `image-arm64` | The container image as an OCI file, with its bill of materials and build record inside |

Before it succeeds it has installed the archives on clean machines with the script and with Homebrew, run the service with the real
launchd and systemd, refused a damaged archive, and used the packages from outside the repository. It stops if a dependency has a
licence that may not be shipped. The archive for Intel Macs is tried under Rosetta only.

With **attest** switched on, GitHub signs a statement that this workflow built these files from this commit. The statement goes
into a public log and stays there, so it is off by default. It costs nothing. This is the signature that CSEC-16 asks for, together
with Apple's below.

## What only the owner can do

| Step | Needs | Can it be undone? |
| --- | --- | --- |
| 1. Decide the version. It is in `Cargo.toml` (`version`, and `version = "=…"` of each crate), `sdk/typescript/package.json` and `sdk/python/pyproject.toml` | Nothing | Yes |
| 2. Run the workflow on `main` with **attest** on | Nothing; free for public repositories | No, the log is public |
| 3. Create the GitHub release with the files of `release` | Nothing | Yes, but copies may exist |
| 4. Homebrew: a public repository `homebrew-tap` with `stewpot.rb` in `Formula/` | Nothing | Yes |
| 5. Image: push it to ghcr.io and make the package public | A token with `write:packages` | Yes, but copies may exist |
| 6. npm: `@stewpot/sdk` | A free account with two-factor sign-in, and the free organisation `stewpot`, if the name is free | After 72 hours hardly |
| 7. PyPI: `stewpot` | A free account with two-factor sign-in, if the name is free | A version can never be used again |
| 8. crates.io: five crates | A free account through GitHub, with a confirmed email address, if the names are free | No, only marked as not to be used |
| 9. macOS: sign with a Developer ID and have Apple check it | Apple's Developer Program, 99 US dollars a year | The certificate can be revoked |

Steps 2 and 3 are enough for `install.sh`. Step 9 is needed only for downloads with a browser and for the desktop app. It is not
prepared: the workflow would need the certificate and a key for Apple's service as secrets.

```sh
# 3. The files of the run, and a draft that nobody sees until you publish it
gh run download RUN-ID --name release --dir dist
gh release create v0.1.0 --draft --prerelease --target COMMIT-OF-THE-RUN dist/*

# 5. With skopeo and docker, from the image artifacts
for a in amd64 arm64; do skopeo copy --all oci-archive:stewpot-image-$a.tar docker://ghcr.io/OWNER/stewpot:0.1.0-$a; done
docker buildx imagetools create -t ghcr.io/OWNER/stewpot:0.1.0 ghcr.io/OWNER/stewpot:0.1.0-amd64 ghcr.io/OWNER/stewpot:0.1.0-arm64

# 6. and 7. From the packages artifact
npm publish stewpot-sdk-0.1.0.tgz
uvx twine upload stewpot-0.1.0-py3-none-any.whl stewpot-0.1.0.tar.gz

# 8. After taking `publish = false` out of Cargo.toml, which is there so that this cannot happen by accident
cargo publish -p stewpot-media -p stewpot-policy -p stewpot-protocol -p stewpot-core -p stewpot
```

A release marked `--prerelease` is not the "latest" one, which is where `install.sh` looks. Until there is a full release, people
give the address: `sh install.sh --from https://github.com/abhirathore2006/stewpot/releases/download/v0.1.0`.

`npm publish` refuses while the package says `"private": true`. That is in the packed file too, so take it out of
`package.json` and run the workflow again before step 6.

Afterwards, correct [Install Stewpot](install.md), [Run Stewpot on a server](deploy.md) and the lines of CLD-17, CSEC-16 and SDK-12 in
[capabilities.md](capabilities.md), which say that nothing is published. crates.io and npm can also trust the workflow itself
instead of a stored token; that is worth setting up after the first release.

## Trying it on your own computer

```sh
cargo build --release -p stewpot-cli
scripts/release.py archive target/release/stewpot aarch64-apple-darwin dist    # one archive
scripts/packages.sh packages                                                   # the SDK packages; needs uv and npm
```
