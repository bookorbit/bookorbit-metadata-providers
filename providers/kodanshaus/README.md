# Kodansha USA metadata provider

BookOrbit metadata from [Kodansha USA](https://kodansha.us), the English-language publisher of
Kodansha's manga and novels (Attack on Titan, Akira, Blue Lock, the Vertical books such as
MONOGATARI). Every record is one volume: its ISBN, release date, page count, cover, description and
tags, with the series and its place in it. It runs beside BookOrbit as a small container.

The key is `kodanshaus`, not `kodansha`: Kodansha in Japan publishes a different, Japanese-language
catalogue, which a provider of its own could cover under that name.

Rust: axum, tokio, reqwest with rustls, serde, serde_json, regex and html-escape. The image is a
static musl binary on `scratch`; rustls carries its own root certificates, so there is nothing else
in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  kodanshaus:
    image: ghcr.io/bookorbit/kodanshaus-provider:0.1.0
    restart: unless-stopped
```

Then add `http://kodanshaus:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t kodanshaus-provider .`, or with a Rust
toolchain, `cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `KODANSHA_URL` | `https://kodansha.us` | |
| `USER_AGENT` | `bookorbit-kodanshaus-provider/<version>` | |
| `REQUEST_INTERVAL_MS` | `500` | Gap between requests sent to kodansha.us |
| `VOLUME_CACHE_MINUTES` | `60` | How long a volume page read is kept |
| `EXCLUDE_ADULT` | `false` | `true` leaves out what Kodansha rates 18+ ("Mature"): searches skip it and a lookup answers `404` |

kodansha.us needs no API key and publishes no rate limit; its pages are served through Cloudflare's
cache. A search reads the site's own series search (a JSON endpoint its pages use) and then one
volume page per record, at most three records, the pages of up to three series read side by side
but still started at least 500 ms apart. A volume read is kept for an hour, so looking up a volume a
search just answered costs nothing. A caller that would wait more than 15 seconds for its turn gets
`429` with `Retry-After` instead.

The provider reads only what the site's `robots.txt` lets every crawler read: `/wp-json/` and the
series and volume pages. It does not use the site's `/?s=` and `/search/` pages, which `robots.txt`
closes.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `kodanshaus`, media `comic` and `book`, lookup, a 1-second `rateLimit`, portrait covers |
| `GET /search?query=&author=&isbn=&mediaType=&limit=` | At most 3 records, fewer when `limit` is lower |
| `GET /book/{id}` | One volume: the series slug and the volume number, `attack-on-titan.5` |

Status codes: `400` no query, `401` bad token, `404` unknown id (or an 18+ one with
`EXCLUDE_ADULT`), `429` with `Retry-After` when kodansha.us throttles or the queue is long, `502`
when kodansha.us fails (a Cloudflare challenge included). Audiobook searches and ISBN-only searches
answer no matches.

## Mapping

- **One record per volume.** The title is the volume page's ("Attack on Titan, Volume 5",
  "BAKEMONOGATARI, Part 1"); the series is the site's series ("MONOGATARI"), with the volume number
  as its position. A box set or one-shot that the site files as volume 0 has no position.
- **Finding the series.** The site's search matches part of a series name. A volume in the query
  ("Vol. 5", "Volume 05", "v05", "#5") is taken off first; a bare number after the title ("Akira
  3") is read as the volume only when the whole title finds nothing, so "Mob Psycho 100" stays a
  title. A subtitle after a colon is dropped when the full title finds nothing. The series named
  exactly as asked comes first (a leading "The" ignored), then names that start with the query,
  shorter first, then the rest; the asked-for `mediaType` breaks ties. Chapter lists
  (`...-chapters` series) are left out.
- **Finding the volume.** The asked-for volume of each of the best series (a series without it is
  passed over), or without a number each series' first volume: volume 1, or the first the series
  page lists. So "Attack on Titan Vol. 5" answers the main series' fifth volume, then the fifth
  of other series whose names start the same (the omnibus, a companion book).
- **Medium:** `comic` for a manga series, `book` for one the site files as a book (the novels,
  art books and guides).
- **ISBN and date** are the print edition's, or the ebook's for a volume only sold digitally (K
  Manga and other digital-first releases). An ISBN in a search moves the volume with that ISBN
  first; there is no search by ISBN alone.
- **Authors** are the creators the volume page names ("By ..."). The page gives no roles, and for
  some series names only the first creator; a box set may name none.
- **Publisher** is Kodansha and the language English, for every record.
- **Genres** are the site's tags ("Made into Anime", "Horror"). A volume Kodansha rates 18+
  ("Mature") also gets `Adult`, so a user can tell; `EXCLUDE_ADULT=true` leaves such volumes out.
- **Cover** is the 1200-pixel JPEG from Kodansha's image service (production.image.azuki.co), which
  serves it to anyone, without cookies or a referer. The pages link the 800-pixel WebP.
- **Description** is the volume's own, as plain text.
- **Link** is the volume page. There is no `bookUrlTemplate`, since an id is not a path on the site.

Known gaps: no search by ISBN, since the site's search reads series names only. No imprint (the
site does not say whether a book is Kodansha Comics or Vertical), no creator roles, no ratings and
no audiobooks. The 1200-pixel cover size is the image service's own convention, not something the
site links; if it stops serving it, covers break until the provider is updated. The page reading
depends on the site's schema.org block and its CSS class names (`volume__hero__title`,
`volume-info__label`), so a redesign of kodansha.us can break it; the tests then fail on the
captured pages too.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real kodansha.us answers captured on 2026-12-16: the series search
as the site sent it, and volume and series pages cut down to their schema.org block and `<main>`
(scripts, inline SVG, image `<source>` lists and most comments removed). The tests serve them from
a stand-in for the site, so they need no network.
