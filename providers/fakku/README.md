# FAKKU metadata provider

BookOrbit metadata from [FAKKU](https://www.fakku.net), the publisher of officially licensed
English hentai manga and doujinshi: its digital chapters, doujinshi, magazine pin-ups, and the
books it sells as e-books and paperbacks. It runs beside BookOrbit as a small container.

**Everything on FAKKU is sexually explicit (18+).** Every record this provider returns carries the
genre `Adult`, so a library can tell these books apart and filter them. There is no switch to
leave adult works out, since FAKKU has nothing else.

Rust: axum, tokio, reqwest with rustls, scraper, serde and regex. The image is a static musl binary
on `scratch`; rustls carries its own root certificates, so there is nothing else in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  fakku:
    image: ghcr.io/bookorbit/fakku-provider:0.1.0
    restart: unless-stopped
```

Then add `http://fakku:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t fakku-provider .`, or with a Rust toolchain,
`cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `FAKKU_SITE` | `https://www.fakku.net` | Where pages are fetched from; for tests and local troubleshooting. Links in answers always point to www.fakku.net |
| `USER_AGENT` | `bookorbit-fakku-provider/0.1.0` | |
| `REQUEST_INTERVAL_MS` | `1000` | Gap between requests sent to FAKKU |
| `MAX_CONCURRENCY` | `1` | Requests to FAKKU in flight at once |

FAKKU has no API and needs no key: the provider reads the same public pages a browser does, which
`robots.txt` allows. FAKKU publishes no rate limits, so the defaults stay at one page at a time, a
second apart. A caller that would wait more than 15 seconds for its turn gets `429` with
`Retry-After` instead, and after FAKKU answers `429` nothing is sent to it until its `Retry-After`
has passed.

FAKKU sits behind Cloudflare. The provider's own user agent is let through today (curl's default
one is not). Should Cloudflare answer with a challenge (`cf-mitigated: challenge`), the provider
answers `502`, never an empty list, so BookOrbit keeps what it has. It does not try to solve
challenges. A request that gets no answer at all is sent once more, a second later.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `fakku`, media `comic`, lookup, a 1-second `rateLimit`, a URL template for work pages, portrait covers |
| `GET /search?query=&author=&mediaType=&limit=` | One FAKKU search page. `limit` defaults to 10, at most 24 (one page) |
| `GET /book/{id}` | A FAKKU work slug, such as `hot-ready-delivery-english` |

Status codes: `400` no query, `401` bad token, `404` unknown id, `429` with `Retry-After` when
FAKKU throttles or the queue is long, `502` when FAKKU fails or answers with a Cloudflare challenge.
A search for nothing FAKKU knows answers `{"matches":[]}`. `mediaType=audiobook` and an ISBN on its
own also answer an empty list: FAKKU has no audiobooks and shows no ISBNs.

## Mapping

- **One record per work page.** FAKKU gives every chapter, doujin, pin-up, volume and book its own
  page, so the provider is volume-level: a search returns the volumes, each with its own id.
- **Ids** are the slug of the work's page (`/hentai/{slug}`), so a record links to its page.
- **Search** sends the whole phrase to FAKKU, which matches titles, artists, circles and tags and
  already finds "Vol. 3" in "marry me vol 3". The asked-for volume is put first, then works by the
  asked-for `author`, then FAKKU's order (newest first). Search records come from the result
  cards: title, artists, cover, series and volume. Looking a record up adds the rest.
- **Series and volume** are read from the title: "Nana & Kaoru Last Year, Vol. 02" is volume 2 of
  "Nana & Kaoru Last Year", as is "Vol.2" or "Volume 2". A bare trailing number is left alone, since
  it is as often a sequel's title ("Black Moon Prophecy 3"). A chapter of a FAKKU book (its page
  names the **Book**) has that book as its series, without a number.
- **Authors** are the credited artists, or the circle when no artist is named.
- **Publisher** is the page's Publisher (FAKKU, Screamo and others).
- **Published**: the **Digital** release date when the page shows one ("2pm August 6th, 2026" is
  `2026-08-06`); for an older book without one, the edition date in the page's JSON-LD; else the
  year of the paperback release. Single chapters from magazines often show no date at all.
- **Description**: the book's blurb. Books have one; single chapters and doujinshi mostly do not.
- **Genres**: `Adult` first, then FAKKU's tags as it writes them ("Vanilla", "MILF", "Full Color"),
  then the parody as `Parody: <series>` unless it is "Original Work".
- **Rating**: a book's review score out of 5 and its number of reviews, from the page's JSON-LD.
  Chapters have none. A chapter's page carries its book's JSON-LD; the provider takes nothing from
  a JSON-LD block that is not about the page itself.
- **Cover**: the full-size cover (1500 px wide) on lookups, the 768 px card image on searches,
  both from img.fakku.net, which serves them without cookies or referer.
- **Page count** and **language** (`en`; FAKKU publishes in English only).

Known gaps: no ISBN (FAKKU does not show them, even for paperbacks), no chapter number within a
book, and no magazine or event (the Magazine and Event rows are not mapped). FAKKU's pages carry no
date for most single chapters.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The tests run against a stand-in for FAKKU serving the pages in `testdata/`, which are real FAKKU
pages captured on 2026-12-16, trimmed to the part the provider reads (head metadata and the work's
details, or the result list): a book (`hot-ready-delivery-english`), one of its chapters, a doujin
volume, a search, and a search with no results.
