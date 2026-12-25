# Amber Explorer

Amber Explorer is an unofficial source-only fork of [Arke](https://github.com/Koimsurai/Arke), based on upstream commit `b5cf70eb8de11f808218fb048af3ad75736f0d2c` (0.15.0). It is intended for personal use and is not an official Arke release.

- Fewer than 100 affected files: a pointer-only confirmation after a two-second countdown.
- 100 or more affected files, including files in nested folders: three separate pointer confirmations; only the final one requires a two-second countdown.
- The confirmation displays the affected file count. Incomplete enumeration displays a lower bound or an unknown count and uses the stricter confirmation flow.
- Confirmation cannot be accepted using keyboard shortcuts. Cancellation remains available.
- Ordinary Delete sends items to the Recycle Bin without a confirmation. Irreversible fallback, permanent removal retries, and Recycle Bin purges use the permanent-delete safeguards.

Modified on 2026-12-25: the fork has its own product name and an amber recolor of the original Arke icon, retaining its shape and attribution. This recolored icon is for personal use only; replace it with a distinct original logo before publishing modified binaries. This local build keeps the legacy Arke executable filename, settings paths and existing Windows integration IDs so it does not lose this user's settings or shortcuts. Automatic application updates are disabled; the source-code link points to this fork. Before distributing binary packages, give them their own application IDs, settings paths, installer IDs and independent update/support infrastructure in accordance with TRADEMARK.md. Do not package over an unmodified Arke installation.

Upstream copyright, AGPL-3.0 license, notices, and trademark terms remain in force. This repository distributes source code only; it does not publish modified binaries under the upstream branding.

## Amber Explorer additions

- In the contents view, right-click one ordinary local folder and choose **Change folder icon…** to open the native Windows icon picker. Existing unrelated desktop.ini settings are preserved; special and redirected folders are excluded.
- **Settings → Appearance → Accent Color** supports a two-color gradient, with a live preview and solid-color compatibility.
- **Settings → File operations → Safe Delete** exposes the ordinary confirmation delay, affected-file threshold, number of large-deletion confirmations, final delay, and the empty-folder exception. The original 2-second / 100-file / 3-confirmation behavior remains the default.
- An explicit permanent deletion of only recursively verified empty local directory trees requires one mouse confirmation without a countdown. Hidden files and named data streams count as contents; unknown paths or reparse points never qualify. The shortcut only removes empty directories nonrecursively, stops if the contents or identity change, and never falls back to an unconfirmed recursive delete. Recycle Bin purges retain confirmation.
