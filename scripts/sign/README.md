# Signing and releasing the desktop app

For a version tag CI builds the installers unsigned and attests them. One person with a Mac
signs the `.dmg`, has Apple notarize it, and adds all installers to the GitHub release of the
tag. The certificate, the passwords and the Apple account stay in that Mac's keychain: never in
the repository, CI, an issue, a log or a message.

| Script | Does |
|---|---|
| `fetch.sh <commit> <folder>` | takes CI's installers of a tagged commit of `main`; checks their checksums and attestation |
| `macos.sh <folder>` | signs, notarizes, staples, checks as Gatekeeper does, writes the checksum |
| `publish.sh <folder> <tag>` | adds the installers and `SHA256SUMS-desktop` to the tag's release |
| `dry-run.sh <dmg>` | CI's proof of `macos.sh` with a certificate made on the spot |

Linux and Windows installers are not signed: Linux has the checksums and the attestation, Windows
is unsigned for now.

## Once, to set the Mac up

1. Xcode's command line tools and the GitHub CLI: `xcode-select --install`, `brew install gh`,
   `gh auth login` (the account needs write access to the repository).
2. The certificate: `security find-identity -v -p codesigning` must list one of the kind
   **Developer ID Application**. Another kind (Apple Development, Apple Distribution, Mac
   Installer) does not do. None: Xcode, Settings, Accounts, Manage Certificates, +, Developer ID
   Application. Only the account holder can.
3. The notary sign-in: `xcrun notarytool store-credentials <profile>`, with a name of your choice.
   It asks for the Apple ID, the team ID and an
   [app-specific password](https://support.apple.com/en-us/102654); type them at its prompts, not
   on the command line.

## Each release

The release itself is CI's: a maintainer pushes the tag `v<version>` ([CONTRIBUTING.md](../../CONTRIBUTING.md#releases)).
The version in `desktop/Cargo.toml` is raised with the fleet's (a test says so). CI keeps the
installers 7 days; after that `gh run rerun <run>` builds them again.

In a checkout of the tagged commit:

```sh
scripts/sign/fetch.sh "$(git rev-parse HEAD)" ~/agent-fleet-release
export SIGN_IDENTITY='<the name of the certificate, or a part only it has>'
export NOTARY_PROFILE='<the profile of step 3>'
scripts/sign/macos.sh ~/agent-fleet-release
```

`macos.sh` checks the certificate and the profile first and stops with one sentence saying what is
missing. It ends with `Signed, notarized and accepted by Gatekeeper`, or leaves no `signed`
folder. macOS may ask once to let `codesign` use the key.

**On another Mac** (Apple silicon), before publishing: send the `.dmg` from
`~/agent-fleet-release/signed` through a browser download or AirDrop, so that macOS marks it as
from elsewhere. Open it, drag the app to Applications, open the app. Expected: at most the question
whether to open an app downloaded from the internet, naming the signer; no "damaged" and no
"cannot be checked". Then choose "Run the fleet on this computer" on a Mac that runs no fleet, or
connect to yours.

Then:

```sh
scripts/sign/publish.sh ~/agent-fleet-release v<version>
```

and the folder can be deleted.

## What comes back to the team

On the issue of the release:

- the commit and tag;
- the last line of `macos.sh`, or the sentence it stopped with;
- the other Mac's macOS version and what it showed, step by step;
- after publishing, the lines of `SHA256SUMS-desktop`.

Not the signer's name, the team ID, the Apple ID or the profile name.

## What only the Mac can prove

CI's dry run proves the order of signing, the hardened runtime flags, the rebuilt `.dmg` and the
signature checks. It cannot prove that Apple accepts the bundle, that the ticket staples, that
Gatekeeper lets it open, or that the signed `agent-fleet` still starts agents under the hardened
runtime.
