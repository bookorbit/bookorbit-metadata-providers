# Manga-Passion metadata provider

BookOrbit metadata from [Manga-Passion](https://www.manga-passion.de), the German manga database:
every German edition (Carlsen, Egmont, Panini, TOKYOPOP, altraverse, KAZÉ, Manga Cult and more)
volume by volume, with ISBNs, release dates, page counts and covers, plus the Japanese work each
translates. It runs beside BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde and regex. The image is a static musl binary on
`scratch`; rustls carries its own root certificates, so there is nothing else in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  mangapassion:
    image: ghcr.io/bookorbit/mangapassion-provider:0.1.0
    restart: unless-stopped
```

Then add `http://mangapassion:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t mangapassion-provider .`, or with a Rust
toolchain, `cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `MANGAPASSION_API` | `https://api.manga-passion.de` | |
| `EXCLUDE_ADULT` | `false` | `true` leaves works Manga-Passion tags `Adult`, `Smut` or `Hentai` out of search answers |
| `MAX_CONCURRENCY` | `2` | Requests in flight to Manga-Passion at once |
| `REQUEST_INTERVAL_MS` | `250` | Gap between the starts of two requests to Manga-Passion |
| `USER_AGENT` | `bookorbit-mangapassion-provider/0.1.0` | |

Manga-Passion's API needs no key and publishes no rate limit; its `robots.txt` allows everything,
and its imprint allows copies for private, non-commercial use. The defaults send at most four
requests a second, and only while a search runs: a title search is two requests, a volume search
usually up to eight. A caller that would wait more than 15 seconds for its turn gets `429` with
`Retry-After` instead, and a `429` from Manga-Passion pauses all requests for as long as it asks.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `mangapassion`, media `book` and `comic`, lookup, a 1-second `rateLimit`, portrait covers |
| `GET /search?query=&author=&mediaType=&limit=` | `limit` defaults to 5, at most 20 |
| `GET /book/{id}` | A Manga-Passion volume id (`4719`), or `e` and an edition id (`e776`) |

Status codes: `400` no query, `401` bad token, `404` unknown id, `429` with `Retry-After` when
Manga-Passion throttles or the queue is long, `502` when Manga-Passion fails. When a volume search
fails part way, the volumes already found are answered with `"partial": true`.

## Mapping

- **A volume in the query finds that German volume.** "Berserk 3", "Berserk Band 3", "Berserk Bd.
  03", "Berserk Vol. 3" and "One Piece #5" answer the volume with that number from the best
  matching editions (at most three): "Berserk 3" answers *Berserk 3*, *Berserk Max 3* and
  *Berserk: Master Edition 3*. A bare number at the end stays part of the title when an edition is
  named with it ("Mob Psycho 100").
- **A title without a volume answers editions**, one record each, from the search answer alone.
  If no edition lists the asked-for volume yet, the editions are answered instead.
- **Matching:** Manga-Passion's search matches any one word, so editions with fewer than half the
  asked-for words in their German, romaji or Japanese title are left out. Then the asked-for
  author's editions first, then one named exactly as asked, one that reaches the asked-for volume,
  print before eBook, and the fewest extra words ("Berserk" before "Berserk Max").
- **Which volume:** the plain book before a variant cover or special edition, a single volume
  before a box holding it. Empty slipcases are never offered.
- **Ids** are Manga-Passion's volume id, or `e` and the edition id for an edition. Records carry
  their page as `url` (`/editions/776/4719`, `/editions/776`).
- **Title** is the edition's title and the volume's number, as German publishers write it: "Berserk
  3", "One Piece 105". A volume's own name ("Ruffys Traum") is the `subtitle`. The series is the
  edition and the number its position.
- **Authors** are the original work's story credits, then its art credits, then a volume's own
  author or illustrator; translators and editors are left out. `originalTitle` is the work's title
  in its own script, as Manga-Passion writes it, and `originalLanguageCode` comes from its country.
- **Publisher** is the German publisher; **language** is `de`.
- **Medium:** `book` for a light novel edition, else `comic`.
- **ISBN** is the volume's ISBN-13 (or ISBN-10), digits only; Manga-Passion writes some with
  hyphens.
- **Published:** the year, and the whole date when Manga-Passion has the day. Announced volumes
  without a date are left undated, not given Manga-Passion's 2999-12-31 placeholder.
- **Pages**, **description** and **cover** come from the volume, the description falling back to
  the edition's. Covers are served from `media.manga-passion.de` without cookies or referer.
- **Genres** are the work's demographic and genre tags ("Seinen", "Fantasy").
- **Adult works:** Manga-Passion's `ageRating` is empty for every edition, so the provider reads
  its tags. A work tagged `Adult`, `Smut` or `Hentai` gets the genre `Adult` (a title search runs
  the same search a second time cut to those tags, since search answers carry no tags). They are
  included unless `EXCLUDE_ADULT=true`.

Known gaps: no ISBN search, since the API has no ISBN filter, so a search with only an `isbn`
answers no matches; no ratings; no audiobooks. A title search answers editions, not volumes, so
those records have no ISBN, date or page count until a volume is asked for. Page counts are missing
for many older volumes, and some volumes have only a year and month.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real Manga-Passion answers captured on 2026-12-16: searches for
"Berserk" and "Killing Stalking" with their adult cuts, an empty search, Berserk's edition and
volume list, *Berserk 3*, the second *Die Tagebücher der Apothekerin* light novel and a 404.
