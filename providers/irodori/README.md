# Irodori Comics metadata provider

BookOrbit metadata from [Irodori Comics](https://irodoricomics.com), the shop that sells officially
licensed English translations of Japanese doujinshi, most of them 18+ and some all-ages (its
"Irodori Aqua" line), plus French, Spanish, Chinese and Thai editions of some. It runs beside
BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde, regex and html-escape. The image is a static musl
binary on `scratch`.

Irodori has no public API. The shop runs on OpenCart, and the provider reads what a visitor's
browser reads: the search box's suggestions and the product pages, one search at a time. Its
`robots.txt` only rules out sorted, filtered and paged listings, which the provider never asks
for. Check that this use fits the shop's terms for you.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  irodori:
    image: ghcr.io/bookorbit/irodori-provider:0.1.0
    restart: unless-stopped
```

Then add `http://irodori:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t irodori-provider .`, or with a Rust toolchain,
`cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `EXCLUDE_ADULT` | `false` | `true` leaves 18+ works out: searches ask the shop's all-ages category only and drop anything without the all-ages badge, and looking up an 18+ work answers `404` |
| `REQUEST_INTERVAL_MS` | `1000` | Gap between requests to the shop. Values under 500 are raised to 500 |
| `IRODORI_SITE` | `https://irodoricomics.com` | Where requests go. Record links always point at irodoricomics.com |

A product page is about 750 KB, most of it the shop's menus, so the provider is gentle: at most
two requests in flight, started at least a second apart. A search with the default limit of 5
is six requests and takes about five seconds. A caller that would wait more than 15 seconds for
its turn gets `429` with `Retry-After` instead.

The shop sits behind Cloudflare. If Cloudflare answers with a challenge or a `403`, the provider
does not try to get past it: it answers `429` with `Retry-After: 300` and sends the shop nothing
for five minutes. A `429` from the shop pauses the provider for as long as the shop asks.

## What it sends to Irodori

The title BookOrbit searches for, and product ids, with the user agent
`bookorbit-irodori-provider/<version>`. The author is never sent; it only orders the results. The
provider logs request paths and status codes, never a title.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `irodori`, comics, lookup, one search at a time a second apart, icon and colour |
| `GET /search?query=&author=&mediaType=&limit=` | `limit` defaults to 5, at most 10 |
| `GET /book/{id}` | An Irodori product id, such as `6918` |

Status codes: `400` no query, `401` bad token, `404` unknown id (or an 18+ one with
`EXCLUDE_ADULT`), `429` with `Retry-After` when the shop throttles or refuses the provider or the
queue is long, `502` when the shop fails. A search where some pages could not be fetched still
answers `200` with `"partial": true`. Audiobook searches answer an empty list without asking the
shop. An ISBN alone is not a query, since the shop has none.

## How it searches

- The search box's suggestions (`index.php?route=journal3/search`) give up to ten products whose
  name, artist or tags hold every word of the query. The provider fetches the best ones' product
  pages, two at a time, for the full record.
- Order: the same title first, then the asked-for number of a series, then names holding every
  word, each in the shop's order; then works by the requested author move to the front.
- A marked volume in the query ("My Wife is an Oni Vol. 7", "#7") is asked as a plain number
  ("My Wife is an Oni 7"); the shop matches each word on its own, so it finds "My Wife Is an Oni
  07".

## Mapping

- **Id** is the shop's numeric product id. Records carry the product's page as `url`.
- **Medium** is always `comic`.
- **Title** is the shop's name without the markers it adds: "(FRENCH)", "(SPANISH)", "(CHINESE)",
  "(THAI)", a leading "[TH]", and "(Physical Book)". The printed edition is its own product, with a
  `Physical Book` tag.
- **Language** comes from those markers, or the French and Chinese imprints' badges, and is `en`
  otherwise.
- **Series:** a number at the end of the title ("My Wife Is an Oni 07", "A Spritz of Subservience
  Part 4") is read as the series and its position (`My Wife Is an Oni`, `7`). The shop has no
  series field, so a title that merely ends in a number of one or two digits is read the same way.
- **Authors:** the artist or circle the shop lists, one per work.
- **Publisher** is always Irodori Comics, the English publisher.
- **Original title** (`originalTitle`) is the Japanese title the shop keeps in its product data,
  when it has one.
- **Description** is the product's description, a paragraph per block.
- **Genres:** `Adult` for every work without the shop's "Irodori Aqua" all-ages badge. The shop's
  own tags go to `tags`, without the ones that only repeat the language ("FR", "TW").
- **Pages** is the shop's page count.
- **Rating** is the average of the shop's 5-star reviews with their count, when a work has any.
- **Cover** is the 850 x 1200 image from the page's schema.org data, which the shop serves to
  anyone without cookies or a referer. The page itself shows guests a placeholder until they pass
  the shop's age check; the placeholder is never used.

Known gaps: no ISBNs and no release dates, which the shop does not show; no circle separate from
the artist; no parody or source series. Search covers what the shop sells now.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real answers captured on 2026-12-16: three product pages (an 18+
work, an all-ages volume, a French translation) cut down by removing the shop's styles, scripts,
header and footer, the page for an unknown id, and the search box's suggestions for three queries
and for one that finds nothing. The server tests run against a fake shop serving them.
