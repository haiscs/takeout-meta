# Changelog

All notable changes to takeout-meta. Versions follow [Semantic Versioning](https://semver.org).

## [1.0.0] - 2026-12-29

First public version.

### Added

- Writes the capture date, place, description and tagged people from Google Takeout's `.json` files
  into JPG, PNG, WebP, HEIC, GIF, MP4 and MOV files (see the README for what each format can hold).
- Sets the *created* and *modified* dates in Windows.
- **Review** shows what would change without writing anything. Files that are already right are
  never rewritten.
- Matches shortened, numbered and edited file names with their `.json`.
- Times that differ by whole hours are treated as a time zone difference and listed separately.
- Motion photo clips, with or without an extension, get their photo's Windows date.
- Optional removal of the `.json` files you no longer need, to the Recycle Bin or permanently.
- Read and write speed in six units, and a list of problems in CSV.
- English and Spanish interface.
