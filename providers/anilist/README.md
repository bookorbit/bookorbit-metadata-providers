# AniList metadata provider

BookOrbit metadata from [AniList](https://anilist.co), the community anime and manga database:
manga, manhwa, manhua, one-shots and light novels, read from its public
[GraphQL API](https://docs.anilist.co). It runs beside BookOrbit as a small container.

[MangaBaka](../mangabaka) also merges AniList's data with five other sources. This provider asks
AniList directly instead, so its answers are as fresh as AniList itself, include adult (18+) works,
and carry AniList's community tags.

Rust: axum, tokio, reqwest with rustls, serde and regex. The image is a static musl binary on
`scratch`; rustls carries its own root certificates, so there is nothing else in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  anilist:
    image: ghcr.io/bookorbit/anilist-provider:0.1.0
    restart: unless-stopped
```

Then add `http://anilist:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t anilist-provider .`, or with a Rust toolchain,
`cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `ANILIST_API` | `https://graphql.anilist.co` | |
| `REQUEST_INTERVAL_MS` | `2000` | Gap between requests sent to AniList |
| `EXCLUDE_ADULT` | unset | `true` (or `1`, `yes`, `on`) leaves out works AniList marks as adult (18+) |
| `TAG_MIN_RANK` | `60` | A tag becomes a genre from this rank (0-100) on |
| `USER_AGENT` | `bookorbit-anilist-provider/0.1.0` | |

AniList needs no API key for public reads. It documents 90 requests a minute per IP, and at times
lowers that to 30; the default gap of 2 seconds stays inside the lower limit. Every search and
every lookup is one request. When AniList says the minute's requests are used up
(`X-RateLimit-Remaining: 0`), the provider waits for `X-RateLimit-Reset` before asking again; when
AniList answers `429`, it passes that on with AniList's `Retry-After` and holds back for as long.
A caller that would wait more than 15 seconds for its turn gets `429` with `Retry-After` instead.

Read AniList's [API terms](https://docs.anilist.co/guide/terms-of-use) before use: use is free,
commercial use too below $150 of revenue a month, and hoarding or mass collection of its data is
not allowed.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `anilist`, media `book` and `comic`, lookup, a 2-second `rateLimit`, portrait covers |
| `GET /search?query=&author=&mediaType=&limit=` | `limit` defaults to 5, at most 20 |
| `GET /book/{id}` | An AniList manga id, or one volume of it (`30002v3`) |

Status codes: `400` no query, `401` bad token, `404` unknown id (or an anime id, or an adult work
with `EXCLUDE_ADULT`), `429` with `Retry-After` when AniList throttles or the queue is long, `502`
when AniList fails.

## Mapping

- **One record per series.** AniList describes a work, not a volume. A volume in the query
  ("Berserk Vol. 3", "Berserk v03", "One Piece #5") is taken off before searching and returned as
  the series position, so a library of volumes gets the right number on each. A bare trailing
  number is left in the title, since it is as often part of one ("Mob Psycho 100").
- **Medium:** AniList's `NOVEL` format is `book`; `MANGA` (which covers manhwa and manhua) and
  `ONE_SHOT` are `comic`. A client can tell a light novel from its manga of the same name.
- **Ids** are AniList's id, with `v` and the volume for a volume (`30002v3`), so looking one up
  again answers that volume. Records carry the work's AniList page as `url`.
- **Title** is AniList's English title, else the romanised one, else the native one, written as a
  shelf would ("BERSERK THE PROTOTYPE" is "Berserk the Prototype"), with the volume when one was
  asked for: "Berserk, Vol. 3". The series name is the same without the volume.
- **Matching:** the asked-for author's work first, then a work named exactly as asked (English,
  romanised, native title or a synonym), then one of the asked-for `mediaType`, then AniList's
  best-match order. A work none of whose names shares a word with the query is left out.
- **Authors** are the staff credited with `Original Creator` or `Original Story`, then `Story &
  Art` or `Story`, then `Art`, in AniList's order of relevance: "Chu-Gong", then Solo Leveling's
  writers and artists. Translators, letterers, editors, supervisors and a light novel's illustrator
  are left out. Names are as AniList writes them, given name first ("Kentarou Miura"). An `author`
  in the query matches names in any order, ignoring separators and long-vowel spellings
  ("Kentaro Miura" finds "Kentarou Miura").
- **Genres** are AniList's genres, then its tags ranked at `TAG_MIN_RANK` or above, leaving out
  tags that spoil this work or any work. AniList's own `Hentai` genre stays as it is.
- **Adult works** are offered by default and carry the genre `Adult`, so a library can tell them
  apart. `EXCLUDE_ADULT=true` asks AniList for all-ages works only.
- **Published** is the series' start, so it is given for the series and for volume 1 only, never
  as a later volume's date.
- **Rating** is AniList's weighted average score (or its mean score) out of 100, on a 5-point
  scale. There is no vote count.
- **Description** is plain text: AniList's `<br>`, `<i>` and links are taken out, entities decoded,
  and `~!spoiler!~` passages dropped.
- **Cover** is AniList's largest cover (`extraLarge`), served from its CDN without cookies or a
  referer. AniList gives no cover size.

Known gaps: no ISBN, publisher, page count or per-volume data, since AniList has none for manga,
so an ISBN-only search is refused (`400`) and a later volume has no publication date. No
language: the record describes the work, not an edition, and AniList only knows the country of
origin. No audiobooks: a search for one answers no matches.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real AniList answers captured on 2026-12-16 with the provider's
own query: a search for "Berserk" (manga, a one-shot and two light novels), Berserk itself
(30002), an adult work about married adults (86283, Harem Marriage), an empty search and
AniList's `404` for an unknown id. The server tests run against a fake AniList serving them.
