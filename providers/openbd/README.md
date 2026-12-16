# openBD metadata provider

BookOrbit metadata for Japanese books and manga volumes. It combines two public sources:

- [openBD](https://openbd.jp), the free ONIX API run by Calil and Hanmoto.com. It has ISBN lookup
  only, no search.
- [NDL Search](https://ndlsearch.ndl.go.jp) (国立国会図書館サーチ), the National Diet Library's
  catalogue. The provider uses its OpenSearch API for title search and for the catalogue record of
  each book.

It runs beside BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde and roxmltree. The image is a static musl binary on
`scratch`.

## What each source gives

openBD has not been the full Japanese book trade database since 2023. Its publisher feed (JPRO)
stopped, and openBD now serves the NDL's catalogue data for most books, converted to ONIX
([notice](https://openbd.jp/news/20230725.html)). Publishers in Hanmoto.com still supply their
own records: cover, description, C-code, page count and release date. For manga, that is a
small share. In random samples of openBD's coverage, about 6% of ISBNs had a cover, and only 1 in
4,000 was a comic with a cover. Most manga from the large publishers (Shueisha, Kodansha,
Shogakukan, Kadokawa and others) come back with **no cover and no description**.

So the NDL catalogue record leads. For nearly every Japanese book since the 1990s, it has the
title, volume number, authors, publisher, date, page count, NDC classification and genre. openBD
adds the publisher's cover, description, C-code and exact release date where they exist.

Neither source has ratings, reader tags or an adult-content flag. Adult works are included like
any other book and are not marked.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  openbd:
    image: ghcr.io/bookorbit/openbd-provider:0.1.0
    restart: unless-stopped
```

Then add `http://openbd:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**. The [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself, run `docker build -t openbd-provider .` or, with a Rust
toolchain, `cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `OPENBD_API` | `https://api.openbd.jp` | |
| `NDL_API` | `https://ndlsearch.ndl.go.jp` | |
| `USER_AGENT` | `bookorbit-openbd-provider/0.1.0` | Sent to both sources |
| `NDL_MAX_CONCURRENCY` | `1` | NDL Search requests in flight at once |
| `NDL_INTERVAL_MS` | `1000` | Gap between NDL Search requests |
| `OPENBD_MAX_CONCURRENCY` | `2` | openBD requests in flight at once |
| `OPENBD_INTERVAL_MS` | `100` | Gap between openBD requests |

Neither source needs a key. NDL Search asks API users not to send requests in parallel and
answers `429` when too many are in flight. It publishes no numeric limit, so the default is one
request at a time, one second apart. openBD is built for bulk use and publishes no limit. A caller
that would wait more than 15 seconds for its turn gets `429` with `Retry-After` instead.

**NDL Search is slow.** A title search it has not answered recently took 3 to 20 seconds in
testing (December 2026). A repeat of the same search comes from its cache in well under a second.
BookOrbit gives a provider 10 seconds by default, so the first search for a title can time out and
the next one succeeds. The provider waits up to 25 seconds for NDL Search, then answers `502`.

## Terms

- **openBD**: data may be used to introduce books, by anyone, free of charge. It must not be
  altered arbitrarily, and cached records must follow openBD's changes and removals
  ([terms](https://openbd.jp/terms/)). The provider passes text through as given. It only reorders
  personal names and splits a volume number off a title. It keeps no data beyond a short in-memory
  cache.
- **NDL Search**: no application is needed for non-commercial use. A service that uses the API
  must say so ([API terms](https://ndlsearch.ndl.go.jp/help/api)). The provider searches only the
  NDL's own catalogue (`dpid=iss-ndl-opac`). If you use this provider in a commercial service,
  apply to the NDL first.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `openbd`, media `book` and `comic`, lookup, a one-second `rateLimit`, portrait covers |
| `GET /search?query=&author=&isbn=&mediaType=&limit=` | `limit` defaults to 5, at most 20. With `isbn`, the book with that ISBN |
| `GET /book/{id}` | An ISBN-13 (an ISBN-10 is read too). Answers the book if either source has it |

Status codes: `400` no query, `401` bad token, `404` unknown ISBN, `429` with `Retry-After` when
either source throttles or the queue is long, `502` when either source fails or times out.

## Mapping

- **One record per volume**, with its own ISBN-13 as the id. There is no series-level record.
- **Search** runs through NDL Search and then asks openBD for all found ISBNs in one request.
  NDL indexes a volume number with the title, so the volume in the query goes along:
  "チェンソーマン 3", "チェンソーマン 第03巻", "チェンソーマン（3）", "Berserk Vol. 3". A bare
  number at the end counts as a volume only after Japanese text ("Mob Psycho 100" stays a title).
  If nothing is found, the search is tried again without the author, then without the volume.
- **Ranking**: the asked-for volume first, then the asked-for `mediaType` (a manga and its light
  novel often share a title and a volume number), then a series named exactly as asked, then the
  catalogue's order. Without a volume, a series comes back in volume order.
- **Author**: written in Japanese, the author is sent to NDL without spaces ("藤本 タツキ" is
  searched as 藤本タツキ). Authors in Latin letters rarely match the catalogue's kanji, and the
  search then falls back to the title.
- **Title** is the catalogue's title and volume ("チェンソーマン 3"). **Series** is the title
  with the volume as its position. A volume written as "VOL.3", "巻1" or "第3巻" reads as its
  number. A non-numeric volume ("上") stays in the title with no position.
- **Subtitle** is the volume's own title where the catalogue has one, such as an English edition's
  "Kill Denji".
- **Medium**: `comic` when the NDC class is 726.1 (manga), the NDL genre is 漫画/manga, or the
  C-code says comics (form 9 or subject 79). Otherwise `book`, which includes light novels and
  books about manga (NDC 726.101).
- **Authors** are the catalogue's creators, in the order a Japanese book prints them: "藤本, タツキ"
  is 藤本タツキ, and "尾田, 栄一郎, 1975-" is 尾田栄一郎. Latin names read given name first. The
  catalogue does not say who wrote and who drew.
- **Publisher** is the catalogue's first publisher, or openBD's imprint.
- **Published**: the year from the catalogue. The date is the publisher's release date from openBD
  where there is one, else the catalogue's year and month.
- **Pages** come from the catalogue ("191p"), else from the publisher's ONIX record.
- **Description** and **cover** come from openBD only. Covers are on `cover.openbd.jp`, which
  serves them without a referer. NDL's own cover API refuses this provider's requests.
- **Genres** are the NDL genre (漫画, 児童図書 and the like) and the C-code's subject (コミックス・劇画,
  日本文学小説・物語). NDL subject headings go to `tags`.
- **Language** is `ja` for books published in Japan. Foreign editions in the NDL catalogue, such as
  VIZ's English manga, are found too and carry no language.
- **Link**: the record's NDL Search page, or its Hanmoto.com page for a book only openBD has.

Known gaps: covers and descriptions are missing for most manga (see above). There are no ratings,
no adult flag, and no audiobooks. There is no search by author alone. Records without an ISBN are
not offered, because they could not be looked up again.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real answers captured on 2026-12-16: NDL Search for
"チェンソーマン" and "チェンソーマン 3", an ISBN lookup, an empty answer and NDL's own 429 error
document; openBD records for a publisher-supplied comic (9784434208423) and two catalogue-derived
ones. The server tests run the provider against a stand-in for both sources.
