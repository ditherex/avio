# Security Policy

## Supported versions

avio has not published a release yet. Security fixes land on the `master` branch
only. Earlier branches and the archived prototype are not supported.

## Reporting a vulnerability

Please do not open a public issue, pull request, or discussion for a security
problem.

Report it privately through GitHub's private vulnerability reporting for this
repository: open the **Security** tab and choose **Report a vulnerability**. If
that option is not visible, contact the maintainer through the email address on
the maintainer's GitHub profile and ask for a private channel.

Include, where you can:

- the affected crate, platform, and commit;
- the steps or input that reproduce the problem;
- the impact you expect, such as memory unsafety in the C interface or a
  crash from a crafted media file.

We aim to acknowledge a report within five business days and to agree on a fix
and a disclosure date with you. Please allow time for a fix before public
disclosure.

## Scope

In scope: the Rust crates, the C interface in `include/media.h` and
`crates/media-capi`, and the build tooling in `xtask`.

Out of scope: issues in third-party dependencies that do not affect avio, and
problems that need a modified local build.
