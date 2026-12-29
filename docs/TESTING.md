# takeout-meta: testing

```powershell
cargo test --release
```

| What | Tests |
|---|---|
| Matching file names with their `.json` | `nombres`, `nombres_nuevos` |
| Dates in file names | `fecha_en_nombre` |
| Time zone rules | `zona_horaria`, `desempate_zona` |
| GPS formats (ISO 6709 and XMP) | `iso6709`, `xmp_gif` |
| Tagged people in XMP | `personas_xmp` |
| Motion photo clips without an extension | `clip_sin_extension` |
| Permanent deletion | `borrar_para_siempre` |

All names, dates and places in the tests are invented.

## Tests that don't run by default

Sending files to the Recycle Bin needs a drive that has it turned on:

```powershell
cargo test --release -- --ignored papelera
```

To run the whole engine on a folder without opening the window:

```powershell
$env:TAKEOUT_DIR = 'C:\TakeoutCopy'
cargo test --release -- --ignored --nocapture carpeta
```

That only reviews. Set `TAKEOUT_APPLY=1` to write the changes, and `TAKEOUT_REMOVE` to `bin` or
`forever` to remove the `.json` files. **Use a copy of your Takeout.**
