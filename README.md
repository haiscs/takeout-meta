<p align="center">
  <img src="icon/takeout-meta.png" width="128" alt="takeout-meta icon">
</p>

<h1 align="center">takeout-meta</h1>

<p align="center">
  Puts the dates, places and people from Google Takeout back into your photos. One small <code>.exe</code>, no setup.
</p>

<p align="center">
  <b>English</b> • <a href="README.es.md">Español</a>
</p>

<p align="center">
  <img src="docs/screenshots/main-en.png" width="620" alt="takeout-meta after reviewing a folder with 304 files">
</p>

When you export Google Photos with Takeout, the date, place, description and people of each photo
often end up in a separate `.json` file. Copy those photos to another gallery and many show up on
the wrong day, or with no place at all.

takeout-meta reads those `.json` files and puts the data back inside your photos and videos. It
also sets the file dates that Windows shows.

> [!NOTE]
> takeout-meta is made for **Windows 10 or 11, 64-bit**. It isn't affiliated with Google.

---

## What it does

- writes the **capture date**, **GPS place**, **description** and **tagged people** into each file
- fixes the *created* and *modified* dates in Windows
- **shows you what would change** before touching anything
- only writes what is missing or different, so running it again on the same folder writes nothing
- checks that the **image itself stays identical** before replacing a photo
- finds the right `.json` even when Google shortened or renumbered its name
- recognizes the clips of motion photos, with or without an extension
- can remove the `.json` files you no longer need, to the Recycle Bin or permanently
- shows its read and write speed, and saves a list of problems for Excel
- English and Spanish interface

---

## Getting started

### 1. Download it

**[Download the latest takeout-meta.exe](https://github.com/haiscs/takeout-meta/releases/latest)**

No installer, no administrator rights, no Visual C++ Redistributable.

### 2. Unzip your Takeout

Extract every Takeout `.zip` into the same folder, so each photo sits next to its `.json`.

### 3. Open it

Double-click `takeout-meta.exe` and pick the Takeout folder, or drag the folder onto the `.exe`.

The `.exe` isn't signed, so Windows SmartScreen may warn you the first time. Click
**More info** and then **Run anyway**.

### 4. Review

Press **Review**. It reads everything and changes nothing. You get a list of what would be done.

<p align="center">
  <img src="docs/screenshots/result-en.png" width="620" alt="Review result: how many photos and videos would get each piece of data">
</p>

### 5. Apply

If the numbers look right, press **Apply changes**.

> [!IMPORTANT]
> Keep a backup of your Takeout, at least until you've checked the result.

---

## What gets written in each format

| Format | Date | Place | Description | People |
|---|---|---|---|---|
| JPG, PNG, WebP | yes | yes | yes | yes |
| HEIC, HEIF | yes | yes | yes | no |
| GIF | yes | yes | yes | yes |
| MP4, MOV, M4V, 3GP | yes | yes | no | no |
| Others (BMP, TIFF, RAW, AVI, MKV…) | Windows date only | no | no | no |

When something can't be stored inside a file, its `.json` is kept.

GIFs have no EXIF, so their data is stored as XMP. Windows Explorer and most phone galleries ignore
XMP in GIFs, but they still see the right Windows date.

---

## Removing the .json files

It's off by default. If you turn it on, a `.json` is only removed when **everything** it holds is
already inside its photo or video.

- **Send to the Recycle Bin** (default): you can get them back. If the drive has no Recycle Bin, or
  it's turned off, nothing is deleted and the app tells you.
- **Delete permanently**: there's no way back.

---

## How it decides

- **The time is different:** it's corrected, even if it's off by one second.
- **The time differs by whole hours:** that's almost always the time zone, so the photo keeps its
  own time. If the file name includes a date that matches Google's, Google's time wins.
- **There's no `.json`:** it uses the date inside the photo, then the one in the file name. If there
  is none, the file is left alone and listed.
- **It's a motion photo clip:** its content isn't touched. It only gets its photo's Windows date.

---

## Is it private?

Yes. takeout-meta works only on your computer and never connects to the internet. The only setting
it saves is the language, in `%APPDATA%\takeout-meta`.

---

## Documentation

- **[Architecture](docs/ARCHITECTURE.md)**: how it's built and why.
- **[Testing](docs/TESTING.md)**: what the automated tests cover and how to run them.
- **[Changelog](CHANGELOG.md)**: what changed in each version.

---

## Building from source

You need Windows 10/11 x64, [Rust](https://rustup.rs) (stable, 1.101 or later) and
**Visual Studio Build Tools 2022** with the *Desktop development with C++* workload.

```powershell
git clone https://github.com/haiscs/takeout-meta.git
cd takeout-meta
cargo build --release
```

The `.exe` ends up in `target\release\takeout-meta.exe`. To run the tests:

```powershell
cargo test --release
```

---

## License

takeout-meta is released under the [MIT License](LICENSE). The libraries included in the `.exe`
and their licenses are listed in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

Made by [@haiscs](https://github.com/haiscs), with Claude (Anthropic's AI assistant) helping on the
code, tests and docs.
