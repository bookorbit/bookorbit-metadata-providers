# Yen Press metadata provider

BookOrbit metadata from [Yen Press](https://yenpress.com), the English publisher of Japanese manga
and light novels and Korean manhwa, with its imprints Yen On (novels), Ize Press (manhwa), JY and
Yen Audio (audiobooks). Every record is one volume: its ISBN, authors, page count, release date,
age rating, genres, description and cover, with its series and place in it. It runs beside
BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde, regex and html-escape. The image is a static musl
binary on `scratch`; rustls carries its own root certificates, so there is nothing else in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  yenpress:
    image: ghcr.io/bookorbit/yenpress-provider:0.1.0
    restart: unless-stopped
```

Then add `http://yenpress:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t yenpress-provider .`, or with a Rust toolchain,
`cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `EXCLUDE_ADULT` | `false` | `true` leaves books Yen Press rates 18+ out: search skips them and a lookup answers `404` |
| `YENPRESS_URL` | `https://yenpress.com` | The site: title pages, and the search page the search key is read from |
| `YENPRESS_SEARCH_API` | `https://enterprise-search.yenpress.com` | The site's search engine |
| `YENPRESS_SEARCH_ENGINE` | `yenpress` | |
| `YENPRESS_SEARCH_KEY` | the site's public key | The read-only key the site's search page hands every visitor |
| `USER_AGENT` | `bookorbit-yenpress-provider/<version>` | |
| `MAX_CONCURRENT_REQUESTS` | `2` | Requests to Yen Press in flight at once |
| `REQUEST_INTERVAL_MS` | `500` | Gap between requests sent to Yen Press |
| `PAGE_CACHE_MINUTES` | `60` | How long a title page that was read is kept |

Yen Press needs no account and publishes no rate limit; its `robots.txt` only closes `/admin`. The
site's search box queries an Elastic App Search engine with a public, search-only key that is
written into every page; the provider asks that engine the same way, and reads the title pages the
site serves to every visitor. If Yen Press replaces the key, the provider reads the new one off the
site's search page and carries on. A caller that would wait more than 15 seconds for its turn gets
`429` with `Retry-After` instead.

A search costs one request to the search engine and one title page per record (at most 10), two
when nothing matched the first volume. Pages are kept for an hour, so a lookup after a search costs
nothing.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `yenpress`, media `book`, `comic` and `audiobook`, lookup, a 1-second `rateLimit`, a URL template for record links, portrait covers |
| `GET /search?query=&author=&isbn=&mediaType=&limit=` | `limit` defaults to 5, at most 10 |
| `GET /book/{id}` | A Yen Press title id: the ISBN and slug of its page, such as `9780759531079-spice-and-wolf-vol-3-light-novel` |

Status codes: `400` no query, `401` bad token, `404` unknown id (or an 18+ one with
`EXCLUDE_ADULT`), `429` with `Retry-After` when Yen Press throttles or the queue is long, `502` when
Yen Press fails. When the search worked but a title page then failed, the records not read yet are
answered from the search alone (title, ISBN, cover, series) and the answer carries
`"partial": true`. With `EXCLUDE_ADULT` those records are left out instead, since only the title
page gives the age rating.

## Mapping

- **One record per volume, per edition.** Yen Press lists the print book, the ebook and the
  audiobook of a volume as separate titles with their own ISBN. A search answers the print edition
  and leaves out its ebook; an ebook-only title is answered as the ebook. An ISBN answers exactly
  the edition it belongs to.
- **Finding the volume.** A volume number in the query ("Vol. 3", "v03", "Volume 3", "#3") is
  taken off and only that volume of the matching series is answered: "Spice and Wolf Vol. 3" is the
  manga's volume 3, the novel's volume 3 and the Collector's Edition's volume 3, in that order.
  Without a number, the first volume of each matching series (or a one-shot named as asked). A
  series named exactly as asked comes first, then its own editions, then a series whose title only
  contains the words. A bare trailing number is the volume only when a series is named exactly
  like the rest ("Kiniro Mosaic 8" is volume 8), and otherwise stays part of the title ("Mob
  Psycho 100").
- **ISBN** in `isbn`, or a query that is an ISBN-10 or ISBN-13, is looked up exactly. An ISBN Yen
  Press does not know falls back to the title in `query`.
- **Medium:** manga, manhwa and comics are `comic`, light novels `book`, Yen Audio `audiobook`.
  An ebook's medium comes from its title ("(light novel)", "(manga)") or its imprint (Yen On is
  novels). Audiobooks answer only a search with `mediaType=audiobook`.
- **Title** is Yen Press's ("Spice and Wolf, Vol. 20 (light novel)"), with the words after its
  colon as the **subtitle** ("Spring Log III").
- **Series** is the series Yen Press files the volume under, as the page shows it, so the manga
  ("Spice and Wolf (manga)"), the novel ("Spice and Wolf") and the audiobook ("Spice and Wolf
  (audio)") stay apart. The sequence is the volume number in the title.
- **Authors** are the writers credited; for a comic, also its artists. A novel's artist or
  illustrator is left out, as are translators, letterers and designers; a title with no writer
  credited takes its artists. **Narrators** are the audiobook's "Read by" credits. An `author` in
  the query moves the records that credit that person first, names in any order.
- **Publisher** is the imprint on the page: Yen Press, Yen On, Ize Press, JY, Yen Audio, or J-Novel
  Club for the J-Novel Club print books Yen Press distributes.
- **Language** is `en`, or `es` for the few Spanish editions ("Solo Leveling, Vol. 1 (Spanish
  Edition Comic)"), which come after the English ones.
- **Date** is the edition's release date; **pages** its page count.
- **Genres** are the page's genre labels. A book Yen Press rates "18+ M (Mature)" also gets the
  genre `Adult`, so a user can tell; `EXCLUDE_ADULT=true` leaves such books out.
- **Cover** is the 408 by 612 pixel image the title page shows, from Yen Press's image server,
  which serves it to anyone without cookies or a referer. Larger sizes need a signature only the
  site can make, so there is no larger cover.
- **Description** is the page's blurb as plain text. A headline above it is left out.
- **Link** is the title page.

Known gaps: no rating, no audiobook running time (the pages do not give one), no ISBN-10 and no
larger cover. Only one ISBN per record: the print book's ebook has its own record with its own
ISBN, reached by that ISBN. Volumes are matched on the number in Yen Press's title; omnibus and
collector's editions number their own volumes. Titles are matched on Yen Press's English names, so
a search by the Japanese or Korean title finds nothing. The title pages are HTML: if Yen Press
changes their markup, lookups answer `502` until the provider is updated.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real Yen Press answers captured on 2026-12-16: search engine
answers for the requests the provider sends, and title pages cut down to the part the provider reads
(from the page's main content to the end of its details), with the inline SVG icons of the shop
links removed. `search-page.html` is the script block of the site's search page that carries the
search key. The tests serve them from a stand-in for the site and its search engine, so they need no
network.
