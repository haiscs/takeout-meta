# takeout-meta: architecture

How takeout-meta is put together and why. For how to use it, see the [README](../README.md); for
tests, [TESTING.md](TESTING.md).

## Source layout

```
src/
  main.rs      Window (egui): folder, review, apply, progress, results
  engine.rs    Everything else: matching, reading, comparing and writing metadata
  lang.rs      Texts in Spanish and English, language detection
build.rs       Puts the icon and version details in the .exe
icon/          App icon, plus a simpler drawing for the window and taskbar
scripts/       Release build and third-party notices
```

Code comments are in Spanish.

## How a run works

1. **Collect.** Walks the folder and pairs each photo or video with its `.json`. Google cuts `.json`
   names at 46 characters counted in UTF-16 units, moves the `(1)` of duplicates and drops trailing
   spaces, so `candidates()` lists every name it could have used. If none exists, the `title` field
   is tried, and then a unique match elsewhere in the Takeout.
2. **Process.** Four worker threads read each file, compare it with its `.json` and, when applying,
   write the differences. The file type comes from its content, not its extension.
3. **Remove.** A `.json` can only go if every file that uses it ended with all the data inside.

Reviewing runs the same code without the writes, so its numbers match what applying does.

## Writing safely

| Format | How it's written | Check before keeping it |
|---|---|---|
| JPG, PNG, WebP | New file next to the original, then a rename | EXIF reads back; image data is byte-identical |
| HEIC | Same | Every item except EXIF is byte-identical |
| GIF | XMP block before the end of the file; only the tail is written | The new XMP reads back |
| MP4, MOV dates | A few bytes, in place | |
| MP4, MOV place | A new `moov` box at the end; the old one is marked as free space | The place reads back |

Video data never moves, so its offsets stay valid. People are stored as `Iptc4xmpExt:PersonInImage`
in XMP, keeping whatever XMP was already there. If a file has a structure the app doesn't
understand, it's left alone and reported.

## Dates

A difference of whole hours (in 15-minute steps, up to 26 hours) is treated as a time zone. The
file keeps its own time unless the date in its name agrees with Google's.

## Building

- `trim-paths` keeps the build computer's folders and user name out of the `.exe`.
  `scripts/build-release.ps1` checks it.
- The C runtime is linked statically (`.cargo/config.toml`).
