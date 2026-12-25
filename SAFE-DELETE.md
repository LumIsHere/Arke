# Personal safe-delete fork

This is an unofficial source-only fork of [Arke](https://github.com/Koimsurai/Arke), based on upstream commit `b5cf70eb8de11f808218fb048af3ad75736f0d2c` (0.15.0). It is intended for personal use and is not an official Arke release.

- Fewer than 100 affected files: a pointer-only confirmation after a two-second countdown.
- 100 or more affected files, including files in nested folders: three separate pointer confirmations; only the final one requires a two-second countdown.
- The confirmation displays the affected file count. Incomplete enumeration displays a lower bound or an unknown count and uses the stricter confirmation flow.
- Confirmation cannot be accepted using keyboard shortcuts. Cancellation remains available.
- Ordinary Delete sends items to the Recycle Bin without a confirmation. Irreversible fallback, permanent removal retries, and Recycle Bin purges use the permanent-delete safeguards.

Upstream copyright, AGPL-3.0 license, notices, and trademark terms remain in force. This repository distributes source code only; it does not publish modified binaries under the upstream branding.
