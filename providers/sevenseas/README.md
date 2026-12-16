# Seven Seas Entertainment metadata provider

BookOrbit metadata from [Seven Seas Entertainment](https://sevenseasentertainment.com), the English
publisher of manga, manhwa, light novels (Airship) and original comics, with its 18+ imprint
Ghost Ship and its romance imprint Steamship. Every record is one volume as Seven Seas lists it: its
ISBN, release date, page count, cover, creators and age rating, with the series and its place in it.
It runs beside BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde, regex and scraper. The image is a static musl binary
on `scratch`; rustls carries its own root certificates, so there is nothing else in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  sevenseas:
    image: ghcr.io/bookorbit/sevenseas-provider:0.1.0
    restart: unless-stopped
```

Then add `http://sevenseas:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t sevenseas-provider .`, or with a Rust toolchain,
`cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `SEVENSEAS_SITE` | `https://sevenseasentertainment.com` | The site, for its pages, its search and its WordPress REST API |
| `EXCLUDE_ADULT` | `false` | `true` leaves out Ghost Ship (18+) books: search skips them and a lookup answers `404` |
| `MAX_CONCURRENCY` | `1` | Requests to the site in flight at once |
| `MIN_INTERVAL_MS` | `500` | Gap between the starts of two requests to the site |
| `USER_AGENT` | `bookorbit-sevenseas-provider/0.1.0` | |

Seven Seas needs no key and publishes no rate limit. The site is WordPress behind Cloudflare, so
the provider sends one request at a time, half a second apart, whatever the clients ask for. A
caller that would wait more than 15 seconds for its turn gets `429` with `Retry-After` instead.

A title search usually costs two or three requests (one to two seconds with the default gap): the
series search, the series page, and the volume's own page when one volume was asked for. An ISBN
search costs three: the site search, the book page and its series page. A lookup costs two: the
book page and its series page, for the genres.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `sevenseas`, media `book` and `comic`, lookup, a URL template for book pages, portrait covers, the `rateLimit` above |
| `GET /search?query=&author=&isbn=&mediaType=&limit=` | `limit` defaults to 5, at most 20. An ISBN may come in `isbn` or as the query |
| `GET /book/{id}` | A book's slug, which is its page: `berserk-of-gluttony-manga-vol-2` |

Status codes: `400` no query, `401` bad token, `404` unknown id (or a Ghost Ship one with
`EXCLUDE_ADULT`), `429` with `Retry-After` when the site throttles or the queue is long, `502` when
the site fails.

## Mapping

- **One record per volume.** Seven Seas has a page per book and a page per series that lists its
  volumes with cover, release date, format and ISBN.
- **Title search:** a volume in the query ("Berserk of Gluttony Vol. 2", "… v02", "… #2") is taken
  off, the rest is looked up with the WordPress REST API's series search, and the volume is taken
  from the best series. Its own page is read too, so the record has its page count and its own
  blurb. Without a volume, the first `limit` volumes of the best series are listed from the series
  page alone; those carry the series' blurb and no page count (a lookup by id fills both).
- **Choosing the series:** the asked-for medium first (`mediaType=book` prefers the light novel,
  otherwise the manga), then a series named as asked, with or without Seven Seas' "(Manga)" /
  "(Light Novel)" tail, then the one with the fewest words beyond the query, then the oldest
  ("Mushoku Tensei" is Jobless Reincarnation, not its sequel). A series none of whose words is in
  the query is left out. When an `author` is given and the first series is not theirs, the next is
  tried. When no series answers, the books themselves are searched, for a query that is a volume's
  own subtitle ("Vampire Cheerleaders Must Die").
- **ISBN search:** the REST API does not search ISBNs, but the site's own search does, as Seven
  Seas prints them. The provider hyphenates the ISBN with the International ISBN Agency's ranges for
  978-0, 978-1 and 979-8 (the groups Seven Seas publishes under), searches for that exact phrase and
  keeps only a book whose page carries the same ISBN. An ISBN-10 is read as its ISBN-13.
- **Medium:** `book` for a light novel or novel (the volume's "Format"), `comic` for manga, manhwa,
  webtoons and graphic novels. `mediaType=audiobook` answers no matches: Seven Seas' audiobooks
  (Siren) are not read.
- **Ids** are the book's slug, and records carry its page as `url`. WordPress answers an unknown
  slug with a redirect to its best guess; the provider never follows it and answers `404`.
- **Title** and **series** are as Seven Seas writes them, "(Manga)" and "(Light Novel)" included,
  so a manga and its light novel stay apart. The series position is the "Vol." or "Book" number in
  the title; a title without one ("Venus Versus Virus Omnibus 1 (1-3)") has none.
- **Authors** are the "Story & Art by" credits. Translators, adapters, letterers and designers are
  left out. Seven Seas does not tell writer from artist there, and writes some names family name
  first ("Isshiki Ichika"); they are kept as written.
- **Published** is the print release date; "Early Digital" dates are not used. Future releases are
  listed with their announced date.
- **ISBN:** `isbn13`, and `isbn10` for a 978 ISBN. Digital-only "[Ebook]" editions have none.
- **Genres** are the series' genres, without the ones that name a format ("Light Novels",
  "Digital Exclusive"). **Tags** carry the imprint (Ghost Ship, Steamship, Airship, …) and the age
  rating as the site shows it ("Teen (13+)", "Older Teen (17+)", "Mature").
- **Adult:** a Ghost Ship book gets the genre `Adult` and the tag `Ghost Ship`. Set
  `EXCLUDE_ADULT=true` to leave them out.
- **Publisher** is "Seven Seas Entertainment", **language** `en`.
- **Cover** is the full-size front cover from the site, which serves it to anyone, without cookies
  or a referer.

Known gaps: no ratings, no price or trim size in the record, no original (Japanese/Korean) title,
writer and artist are not told apart, and a listed volume has no page count until it is looked up.
Audiobooks are not covered.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real answers from sevenseasentertainment.com captured on
2026-12-16: REST API search results as they came, and book, series and search pages cut down to
their content block (header, sidebar, retailer links and footer removed). The adult fixture is a
Ghost Ship memoir about adults.
