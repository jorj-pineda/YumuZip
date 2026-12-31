# Search

Search finds songs, albums, artists and playlists, offers completions while the user types, and works signed out.

## Sub-features

- `search-open` shows the Search page with the field focused.
- `search-suggest` lists completions under the field.
- `search-results` lists songs for the query.
- `search-kinds` switches between Songs, Albums, Artists and Playlists.
- `search-empty` says when nothing matches.

## How to get to it (user POV)

- Click **Search** in the sidebar.
- Press `Cmd+2`, `Cmd+F` or `Cmd+K` anywhere.
- Press `/` outside a text field.

## Driving it with yumuzip-verify

Preconditions: the baseline, and internet access.

- **Open.** `$V click Search`, then `$V wait "Songs, albums"`. For the other entry points, start each from Home (`$V key cmd+1`): `$V key cmd+2`, `$V key cmd+f`, `$V key cmd+k` and `$V key /`. The page opens and no slash is typed.
- **Suggest.** `$V type "daft punk"`, then `$V wait "daft punk one"`. A list opens under the field. Take `$V shot search-suggest`.
- **Results.** `$V key enter`, then `$V wait "Daft Punk •"`. Rows show a title, artist, album and length.
- **Kinds.** `$V click Albums`, then `$V wait "Album • Daft Punk"`. Every row is an album.
- **No matches.** `$V key cmd+2`, `$V key cmd+a`, `$V type "zzqqxxjjvv"`, `$V key enter`, `$V wait "No "`. The page names the open tab and the query.
- **Proof.** `$V shot search-songs` after Results, `$V shot search-albums` after Kinds, and `$V shot search-empty` after No matches.

## Gotchas

- With the list of completions open, the query is on screen twice, so `click "daft punk"` refuses.
- Completions and song order change between runs.
- Rarely, no list appears (2 of about 28 tries, cause unknown; the app shows nothing when that request fails). Report the miss, change the text to ask again, and note whether a list came back.
- Searching from a tab other than Songs keeps that tab open.
