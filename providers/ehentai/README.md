# E-Hentai metadata provider

BookOrbit metadata from the [E-Hentai](https://e-hentai.org) galleries, the large community archive
of doujinshi, manga and artist CG. It runs beside BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde, regex and html-escape. The image is a static musl
binary on `scratch`.

**Adult content.** Most of E-Hentai is sexually explicit. Adult galleries are included by default
and marked with the genres `Adult` and `Hentai`; set `EXCLUDE_ADULT=true` to offer only E-Hentai's
all-ages category, Non-H.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  ehentai:
    image: ghcr.io/bookorbit/ehentai-provider:0.1.0
    restart: unless-stopped
```

Then add `http://ehentai:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t ehentai-provider .`, or with a Rust toolchain,
`cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `EXCLUDE_ADULT` | `false` | `true` searches only the Non-H category and answers `404` for an adult gallery's id |
| `EHENTAI_INTERVAL_MS` | `1500` | Gap between requests sent to E-Hentai |
| `EHENTAI_SITE` | `https://e-hentai.org` | Gallery search, and the base of page links |
| `EHENTAI_API` | `https://api.e-hentai.org/api.php` | The metadata API |
| `USER_AGENT` | `bookorbit-ehentai-provider/0.1.0` | |

E-Hentai needs no account or key. It bans an IP that loads pages too fast, and its
[API documentation](https://ehwiki.org/wiki/API) allows 4-5 requests in a row before a pause of
about 5 seconds. The provider therefore sends one request at a time, at least 1.5 seconds apart,
however many clients ask at once. A search costs one search page and one API call, or two search
pages when an `author` finds nothing (see below). A caller that would wait more than 15 seconds for
its turn gets `429` with `Retry-After` instead. If E-Hentai bans the IP anyway, its "temporarily
banned" page is answered as `429` with the ban's remaining time as `Retry-After`.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `ehentai`, media `comic`, lookup, one request at a time 1.5 s apart, icon and colour |
| `GET /search?query=&author=&language=&mediaType=&limit=` | `limit` defaults to 5, at most 20. A gallery address as `query` answers that gallery |
| `GET /book/{id}` | `<gid>_<token>`, as in the gallery's address `https://e-hentai.org/g/<gid>/<token>/` |

Status codes: `400` no query, `401` bad token, `404` unknown id (or an adult one with
`EXCLUDE_ADULT`), `429` with `Retry-After` when E-Hentai throttles or bans, or the queue is long,
`502` when E-Hentai fails or answers a page that is not a search result.

## Mapping

- **Search.** E-Hentai's search lists the newest galleries first and has no relevance order. The
  provider searches the Doujinshi, Manga, Artist CG and Non-H categories for the title alone: a
  query that is a file name in E-Hentai's own convention, `(C101) [Circle (Artist)] Title (Parody)
  [English] [Translator]`, loses the event, credits and notes first, so every release and
  translation of the work is found. `author` is added to the search, and dropped again when the two
  together find nothing ("Shindo L" is tagged `shindol`). Up to 25 hits are then fetched from the
  API in one call and ranked: the asked-for author's galleries first, then those in the asked-for
  language (`language`, else a language the query names, such as `[English]`), then by how many
  title words they share with the query, then newest first. Expunged galleries are left out.
- **One record per gallery.** A gallery is one upload: each translation of a doujinshi is its own
  record, with its own id, language and page count.
- **Title** is the gallery's name without E-Hentai's naming convention: the event, the
  `[Circle (Artist)]` credit and the trailing `[...]`, `{...}` and `=...=` notes go, as does a
  `(...)` that names the parody, a character, the magazine (`(COMIC HOTMiLK 2015-08)`) or a
  language. Other brackets, such as `(Part 1)` or `(incomplete)`, stay. Where the name gives an
  original and a translation, `Namaiki | Cheeky`, a translated gallery takes the translation and a
  Japanese one the original. The Japanese name, cleaned the same way, is `originalTitle`.
- **Authors** are the `artist:` tags. **Publisher** is the `group:` tags, the circle, as a
  doujinshi circle is what publishes it; with no artist tag the circle is the author too. Tags are
  lower case, so names are spelled as the title's credit spells them (`ShindoL`, `DA HOOTCH`), or
  in title case when the title does not credit them.
- **Language** is the `language:` tag as ISO 639-1. A gallery with no language tag has none:
  E-Hentai often leaves Japanese untagged, but not always.
- **Genres** are the category (`Doujinshi`, `Manga`, `Artist CG`, `Non-H`), then `Adult` and
  `Hentai` for every category but Non-H, then the `female:`, `male:`, `mixed:` and `other:` tags
  in title case.
  **Tags** are the `parody:` and `character:` tags. A parody is not used as the series: it names
  the work parodied, not a run of books.
- **Published** is the year the gallery was uploaded, which is the only date E-Hentai has. For a
  scan of an older book it is later than the print date.
- **Pages** is the gallery's file count. **Rating** is E-Hentai's 5-point user rating; there is no
  vote count.
- **Cover** is E-Hentai's thumbnail of the first page on `ehgt.org`, about 250 pixels wide. It
  loads without cookies or a referer.
- **Medium** is always `comic`; an `audiobook` search answers an empty list.

Known gaps: no description, ISBN, series or print publisher, which E-Hentai does not record; small
covers; only the newest 25 hits of a search are ranked, so a common title with many newer
namesakes may need the author or the exact file name to be found. ExHentai, which needs a logged-in
account, is not supported.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real E-Hentai answers captured on 2026-12-16: a search page for
"Onna Yuusha no Tabi shindol", the API's metadata for its 18 galleries and for one more, and a
search with no hits. They were chosen for tags that involve adults only. The ban page in the tests
follows the wording of E-Hentai's ban message, since a real one cannot be captured without getting
banned.
