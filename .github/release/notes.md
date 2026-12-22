## Files

| File | Content |
| :--- | :--- |
| `playdqmj1-server-linux-x86_64.tar.gz`, `playdqmj1-server-linux-aarch64.tar.gz` | Binary for glibc 2.36 or later, licenses, deployment files, `version.json` |
| `*.cdx.json` | CycloneDX bill of materials of each target |
| `*.sigstore.json` | Provenance attestation of each archive and bill of materials |
| `SHA256SUMS`, `SHA256SUMS.asc` | Checksums and their signature by the release key |

The battle tables are not part of the release.

## Update

```bash
playdqmj1-install server @VERSION@
```

`playdqmj1-install --rollback server` returns to the former version.

## First installation

Verify the archive as below, extract it, then follow `deploy/README.md`.

## Verification

The primary fingerprint of the release key is `7AF3AFFCF7102D5D244F1D6F73F4573A6E278260`.

```bash
base=https://github.com/@REPOSITORY@/releases/download/v@VERSION@
archive=playdqmj1-server-linux-$(uname -m).tar.gz
curl -fsSLO "$base/$archive" -O "$base/$archive.sigstore.json" -O "$base/SHA256SUMS" -O "$base/SHA256SUMS.asc"
curl -fsSL https://raw.githubusercontent.com/@REPOSITORY@/main/.github/release/playdqmj1-release-key.asc | gpg --import
gpg --verify SHA256SUMS.asc SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify "$archive" --bundle "$archive.sigstore.json" --repo @REPOSITORY@ \
  --cert-identity "https://github.com/@REPOSITORY@/.github/workflows/release.yml@refs/tags/v@VERSION@"
```

`gpg --verify` must print `Good signature` and the fingerprint above.
