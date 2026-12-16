# BOOK☆WALKER metadata provider

BookOrbit metadata from [BOOK☆WALKER](https://bookwalker.jp), KADOKAWA's Japanese ebook store.
BookWalker lists each manga and light novel volume as its own product, so this provider answers
volume by volume: the series and the volume number, authors, publisher, label, release date, page
count, description, genres, rating and cover. It runs beside BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde, regex and html-escape. The image is a static musl
binary on `scratch`; rustls carries its own root certificates, so there is nothing else in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  bookwalker:
    image: ghcr.io/bookorbit/bookwalker-provider:0.1.0
    restart: unless-stopped
```

Then add `http://bookwalker:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t bookwalker-provider .`, or with a Rust
toolchain, `cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `BOOKWALKER_SITE` | `https://bookwalker.jp` | Where requests go. Record links always point at `https://bookwalker.jp` |
| `USER_AGENT` | `bookorbit-bookwalker-provider/0.1.0` | |
| `REQUEST_INTERVAL_MS` | `500` | Gap between requests sent to BookWalker; never less than 200 |

BookWalker needs no account or key and publishes no rate limit. The provider sends at most two
requests at once, each at least `REQUEST_INTERVAL_MS` after the last, and asks for compressed
pages. A search is one result list and one product page per match, so the default 5 matches take
about 4 seconds. A caller that would wait more than 8 seconds for its turn gets `429` with
`Retry-After` instead. When BookWalker answers `429`, the provider passes it on and sends nothing
until the `Retry-After` it was given has passed.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `bookwalker`, media `book` and `comic`, lookup, a URL template for record links, portrait covers |
| `GET /search?query=&author=&mediaType=&limit=` | `limit` defaults to 5, at most 10 |
| `GET /book/{id}` | A BookWalker product id, the UUID in `https://bookwalker.jp/de<uuid>/` |

Status codes: `400` no query, `401` bad token, `404` unknown id, `429` with `Retry-After` when
BookWalker throttles or the queue is long, `502` when BookWalker fails or answers a page the
provider cannot read.

## Mapping

- **Search.** The provider reads the result list BookWalker's own search page loads
  (`/prx/list-inner-content/`), which is the list without the store around it, then each picked
  product's page. Product pages carry schema.org JSON-LD (title, description, category, publisher,
  rating, cover) and an "作品情報" (about this work) table with the series, credits, label and
  dates; both are read.
- **Volumes.** A volume in the query ("葬送のフリーレン 3", "第3巻", "3巻", "（３）", "Vol. 3", "#3")
  is searched for with its number, one entry per volume, and the asked-for volume comes first: the
  number right after the title before a number elsewhere ("ソードアート・オンライン5" before
  "ソードアート・オンライン プログレッシブ5"). If BookWalker finds nothing with the number, the title
  alone is searched. Without a volume, the list is grouped by series, so each work and edition (the
  manga, its light novel, a novelisation) is offered once, as its first volume.
- **Order:** the asked-for author first (the list shows only the first author), then the asked-for
  medium, then the asked-for volume, then regular editions before special editions and free
  samples (特装版, お試し版), then a series named exactly as asked, then BookWalker's order.
- **Ids** are BookWalker's product UUIDs; records carry the product page as `url`.
- **Title** is BookWalker's, as written ("葬送のフリーレン（１）", full-width digits and spaces kept).
  **Series** is BookWalker's series name without the label it appends ("葬送のフリーレン（少年サンデー
  コミックス）" is "葬送のフリーレン"), and the **volume** is the number after the series name in the
  title, or else the number at its end. What follows the number is the **subtitle**
  ("ソードアート・オンライン24　ユナイタル・リングIII" has "ユナイタル・リングIII").
- **Medium:** `comic` for BookWalker's マンガ categories, `book` for light novels (ライトノベル,
  新文芸), fiction and everything else. BookWalker sells no audiobooks, so a search for
  `audiobook` answers `[]`.
- **Authors** are the credits that wrote or drew the book: 著者, 著, 原作, 作画, 漫画 and the like,
  in the page's order. Novel illustrators (イラスト), character designers, script writers and
  translators are left out; when nothing else is credited, everyone is kept.
- **Publisher** is the 出版社 row; the **label** (imprint, "電撃文庫") goes to `tags`.
- **Published** is the printed edition's date (底本発行日), which the ebook is made from, falling back
  to the ebook's release date (配信開始日). A printed date given only to the month ("2014/6") gives
  the year alone.
- **Pages** is BookWalker's ページ概数: the page count in its app at the standard text size, an
  approximation for novels.
- **Rating** is the store's 5-point average with its review count, when a volume has reviews.
- **Genres** are the page's ジャンル tags as BookWalker writes them ("少年マンガ", "ファンタジー").
- **Cover** is the 496x780 image the page shares (`c.bookwalker.jp/.../t_700x780.jpg`); it is
  served to anyone, without cookies or a referer. Its content type is `binary/octet-stream`, but the
  bytes are a JPEG.
- **Language** is always `ja`.

Known gaps:

- **No ISBN.** BookWalker does not show the ebooks' ISBNs (nor the printed editions'), so there is
  no ISBN search and no ISBN in the records.
- **Japanese only.** English queries ("Berserk Vol. 3") find nothing unless BookWalker carries the
  title under that name; search in Japanese ("ベルセルク 3").
- **No adult (18+) titles.** BookWalker keeps them in a separate R18 section that needs a logged-in
  account (`r18.bookwalker.jp` sends a visitor to the login page); there is no plain
  age-confirmation cookie to send. Everything the provider can reach is marked `general`, and there
  is no switch to exclude anything. Should BookWalker ever mark a reachable page `adult`, the record
  gets the genre `Adult`.
- **Global BookWalker** (global.bookwalker.jp, the English store) moved to bookwalker.com, which
  refuses requests from servers (403). It is not covered.
- The provider reads BookWalker's pages, not an API, so a redesign of the store can break it. It
  answers `502`, never an empty list, when a page is not what it expects.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real BookWalker answers captured on 2026-12-16: search lists cut
to their first entries, and product pages cut to the parts the provider reads (the head's meta and
JSON-LD, the 作品情報 and ジャンル sections). Reader reviews are removed from the JSON-LD. The tests
serve them from a stand-in for BookWalker and cover search, volume queries, ranking, lookups,
unknown ids, `429` with `Retry-After`, failures as `502`, partial answers and the auth token.
