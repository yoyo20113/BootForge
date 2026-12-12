# Theme pictures

The background pictures of the picture themes are **not part of this repository** (they are
illustrations owned by their authors). Without them BootForge only has its Dark theme.

To get the picture themes, put your own images here before building:

| File | Theme |
|---|---|
| `beach.webp` | Beach |
| `library.png` | Library |
| `pink.webp` | Pink |

PNG or WebP. Each one is built into the exe when present; its focus point (the part kept in
view when the picture is cropped to the window) and its accent color are set in
`src/theme.rs`.
