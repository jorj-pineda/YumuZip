# Browse

The sidebar opens Home, Library and History, and cards and rows open album, artist and playlist pages the user can go back from.

## Sub-features

- `browse-home` shows public shelves such as New releases.
- `browse-album` opens an album's page and songs.
- `browse-back` returns to the page before.
- `browse-library` asks a signed-out user to sign in.
- `browse-history` lists songs played in YumuZip, or says there are none.

## How to get to it (user POV)

- Click **Home**, **Library** or **History** in the sidebar.
- Press `Cmd+1` for Home or `Cmd+3` for Library.
- Click a card on Home or an album in Search.
- Go back with the arrow at the top left, `Cmd+[` or `Alt+Left`.

## Driving it with yumuzip-verify

Preconditions: the baseline, and internet access for Home and albums.

- **Home.** `$V key cmd+1`, then `$V wait "New releases"`. Covers fill in after the titles.
- **Album.** Search for `daft punk` and open Albums as in [Search](search.md), then `$V click Discovery` and `$V wait Aerodynamic`. The page shows the title, artist, year and numbered songs. Take `$V shot browse-album`.
- **Back.** `$V key cmd+[`, then `$V wait "Album • Daft Punk"`. The Albums results are back, with the query still in the field.
- **Library.** `$V click Library`, then `$V wait "Sign in to YouTube Music"`.
- **History.** `$V click History`, then `$V wait "Songs you play will show up here"`.
- **Proof.** A shot of each page.

## Gotchas

- Home's shelves change daily. Read `$V text` before choosing a card.
- Never click `Sign in with a code` on Library.
- History stays empty signed out, because playing needs an account.
