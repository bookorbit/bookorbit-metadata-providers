# MangaDex metadata provider

BookOrbit metadata from [MangaDex](https://mangadex.org), the community manga database and reader:
manga, manhwa, manhua, webtoons and doujinshi, with English titles and descriptions, creators,
genres, ratings and per-volume covers. It runs beside BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde and regex. The image is a static musl binary on
`scratch`; rustls carries its own root certificates, so there is nothing else in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  mangadex:
    image: ghcr.io/bookorbit/mangadex-provider:0.1.0
    restart: unless-stopped
```

Then add `http://mangadex:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t mangadex-provider .`, or with a Rust toolchain,
`cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `MANGADEX_API` | `https://api.mangadex.org` | |
| `MANGADEX_UPLOADS` | `https://uploads.mangadex.org` | Where cover links point |
| `MANGADEX_SITE` | `https://mangadex.org` | Where record links point |
| `MANGADEX_LANGUAGE` | `en` | Language preferred for titles, descriptions and covers when the client sends no `language` |
| `MANGADEX_CONTENT_RATINGS` | `safe,suggestive,erotica,pornographic` | Which of MangaDex's content ratings are searched and looked up |
| `EXCLUDE_ADULT` | `false` | `true` leaves adult works (erotica, pornographic) out of search and lookup, the same as `MANGADEX_CONTENT_RATINGS=safe,suggestive`. With both set, it takes those two off whatever the list names |
| `MAX_CONCURRENCY` | `2` | Requests to MangaDex in flight at once |
| `MIN_INTERVAL_MS` | `300` | Gap between the starts of two requests to MangaDex |
| `USER_AGENT` | `bookorbit-mangadex-provider/0.1.0` | |

MangaDex needs no API key for reading. It allows about 5 requests a second per IP address across
its whole API, and an address that keeps asking while throttled is banned for a while; the defaults
stay at about 3 a second. When MangaDex answers `429`, no request leaves the provider until its
`Retry-After` (or `X-RateLimit-Retry-After`) has passed, and a caller that would wait more than 15
seconds for its turn gets `429` with `Retry-After` instead. MangaDex refuses spoofed browser
User-Agents, so the provider says who it is.

MangaDex's [acceptable usage policy](https://api.mangadex.org/docs/) asks that it be credited, and
that the API not be used for anything with ads or paid access. BookOrbit names the source on every
record it fills.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `mangadex`, media `comic`, lookup, a `rateLimit` of one search at a time 900 ms apart, portrait covers |
| `GET /search?query=&author=&language=&mediaType=&limit=` | `limit` defaults to 5, at most 20. `language` picks the title, description and cover edition |
| `GET /book/{id}?language=` | A MangaDex manga id, or one volume of it (`801513ba-a712-498c-8f57-cae55b38cc92v3`) |

Status codes: `400` no query, `401` bad token, `404` unknown id or an excluded content rating (an
adult one with `EXCLUDE_ADULT`), `429` with `Retry-After` when MangaDex throttles or the queue is
long, `502` when MangaDex fails.

A search or a lookup costs MangaDex two requests (the record and its statistics), and one to three
more for a volume's covers, one page of 100 covers each.

## Mapping

- **One record per series.** MangaDex describes a series, not a volume. A volume in the query
  ("Berserk Vol. 3", "Berserk v03", "One Piece #5") is taken off before searching and returned as
  the series position, so a library of volumes gets the right number on each. A bare trailing
  number is left in the title, since it is as often part of one ("Mob Psycho 100").
- **Ids** are MangaDex's manga id, with `v` and the volume for a volume, so looking one up again
  answers that volume. Records carry the series' page as `url`.
- **Title** is the one in the asked-for language (`MANGADEX_LANGUAGE` or the request's `language`),
  else the English one, from the main title or the alternatives, else MangaDex's main title, which
  is most often the romanized original ("Sousou no Frieren"). Catalogue capitals are tidied ("ONE
  PIECE" is "One Piece"). With a volume: "Berserk, Vol. 3"; the series name is the same without it.
- **Matching:** MangaDex's search matches inside words and ranks loosely, so the provider asks for
  30 series and ranks them itself: the asked-for author's first, then a series named exactly as
  asked, then the work before fans' doujinshi of it, then the most followed. A series none of whose
  names shares a whole word with the query ("Berserker" for "Berserk") is left out.
- **Cover:** for a volume, that volume's cover from MangaDex's cover list, in the asked-for
  language's edition, else the original's, else any. Only the best match of a search gets its
  volume's cover, since each costs a request; a lookup always does. Without a cover for that
  volume, and for a series, the record carries MangaDex's main cover, which is usually the latest
  volume's. Covers are the full-size originals.
- **Authors** are MangaDex's author credits, falling back to the artists, written as MangaDex
  writes them: family name first for Japanese, Korean and Chinese creators ("Miura Kentarou"). An
  `author` in the query matches in any order and with long vowels folded ("Kentaro Miura").
- **Description** is in the asked-for language, else English, as plain text. The credits and links
  that editors add below a rule (`___`) are left out.
- **Genres** are MangaDex's genre and theme tags, the demographic ("Seinen", "Shounen") and `Adult`
  for works rated erotica or pornographic. Format and content tags ("Long Strip", "Doujinshi",
  "Gore") go to `tags`.
- **Published** is the year the series started, so it is given for the series and for volume 1
  only, never as a later volume's date.
- **Rating** is MangaDex's Bayesian rating out of 10 on a 5-point scale. There is no vote count.
- **Original language** goes to `originalLanguageCode` (`ja`, `ko`, `zh`). There is no
  `languageCode`: MangaDex does not know which edition a file is.
- **Media type** is always `comic`: MangaDex holds no novels. A search for audiobooks answers no
  matches.

Known gaps: no ISBN, publisher, page count or per-volume description or date, since MangaDex has
none. Volume numbers come from the file's title, not from MangaDex. MangaDex serves a placeholder
for an image hotlinked from another site, so covers load when fetched by a server without a
`Referer`, as BookOrbit does when it saves a cover. MangaDex also redirects requests with a browser
User-Agent to a challenge page, and BookOrbit's search-result preview proxy sends one, so the
preview may stay blank while the saved cover is right.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real MangaDex answers captured on 2026-12-16: a search for
"Berserk" (30 series asked for), Berserk's record, its first 100 covers, the statistics of the searched
series, an empty search and an unknown id. Four pornographic or erotica records whose characters
are not clearly adults were taken out of the search and its statistics.
