# nhentai metadata provider

BookOrbit metadata from [nhentai](https://nhentai.net), the doujinshi and hentai manga archive,
read through its [official API](https://nhentai.net/api/v2/docs). It runs beside BookOrbit as a
small container.

**Everything on nhentai is adult content.** Every record is marked as such (see Mapping), and
there is no switch to leave adult works out: there would be nothing left. Add the provider only if
your library is meant to hold 18+ material.

Rust: axum, tokio, reqwest with rustls, serde and regex. The image is a static musl binary on
`scratch`; rustls carries its own root certificates, so there is nothing else in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  nhentai:
    image: ghcr.io/bookorbit/nhentai-provider:0.1.0
    restart: unless-stopped
```

Then add `http://nhentai:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t nhentai-provider .`, or with a Rust toolchain,
`cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `NHENTAI_API` | `https://nhentai.net` | Where the `/api/v2` endpoints live |
| `NHENTAI_API_KEY` | unset | An API key from your nhentai account settings, sent as `Authorization: Key …`. Optional; keyed callers get nhentai's higher limits |
| `USER_AGENT` | `bookorbit-nhentai-provider/0.1.0` | nhentai asks API clients for a descriptive one |
| `SEARCH_PER_MINUTE` | `8` | Searches sent to nhentai in any minute |
| `GALLERY_PER_MINUTE` | `16` | Gallery reads in any minute |
| `TAGS_PER_MINUTE` | `12` | Tag lookups in any minute |
| `MIN_INTERVAL_MS` | `1000` | Gap between any two requests to nhentai |

The API needs no key. Without one, nhentai allows 10 searches, 20 gallery reads and 15 tag lookups
a minute per IP address (its `429` answers carry the limit); the defaults stay below that and leave
room for a browser on the same address. One request is in flight at a time. A caller that would
wait more than 15 seconds for its turn gets `429` with `Retry-After` instead, and after nhentai
itself answers `429`, the provider sends nothing more to that endpoint until nhentai's
`Retry-After` has passed. With an API key, raise the per-minute values to what nhentai gives your
key.

nhentai sits behind Cloudflare. The provider makes plain requests with its own User-Agent and does
not try to get past a bot check: if Cloudflare challenges a request, the provider answers `502`,
never an empty list. The `/api/v2` endpoints answer such requests today; nhentai's older `/api`
endpoints do not, so the provider does not use them.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `nhentai`, media `comic`, lookup, a `rateLimit` paced to the search limit, a URL template for gallery pages, portrait covers |
| `GET /search?query=&author=&mediaType=&limit=` | `limit` defaults to 5, at most 10. A query that is a gallery number (`177013`, `#177013`) or a gallery address looks that gallery up instead |
| `GET /book/{id}` | An nhentai gallery number |

Status codes: `400` no query, `401` bad token, `404` unknown id, `429` with `Retry-After` when
nhentai throttles or the queue is long, `502` when nhentai fails or Cloudflare challenges the
request.

## Mapping

- **Ids** are nhentai's gallery numbers; records carry the gallery's page as `url`
  (`https://nhentai.net/g/{id}/`).
- **Search** is one call to nhentai's search, most favourited first, then one tag lookup for the
  hits' tags (tags are cached for a day, so later searches mostly skip it). A gallery credited to
  the asked-for `author` moves to the front. Quotes, colons and leading `-` are taken out of the
  query, since nhentai would read them as filters.
- **Title**: nhentai's English title without its naming convention: the event and
  circle in front, `(C95) [Circle (Artist)]`, and the parody, language, translator and edition
  notes behind, `(Parody) [English] [Translator] [Digital]`. A title in the usual "romanised |
  translated" form gives the translation: "Kenki-tachi no Kyouen | Banquet of Swordswomen" is
  "Banquet of Swordswomen".
- **Original title** (`originalTitle`) is the Japanese title cleaned the same way, else the
  romanised one.
- **Authors** are the artist tags; **publisher** is the group (circle) tags, joined with commas.
  nhentai writes tag names in lower case; they are given as words, "mifune seijirou" is "Mifune
  Seijirou", and an alias after a bar is dropped.
- **Tags**: the parodies (not "original") and the characters, so "Soulcalibur", "Ivy Valentine".
  They are not given as a series: a parody names the source work, not a series the gallery is in.
- **Genres**: the category ("Doujinshi", "Manga", "Artist CG" …), then `Hentai` and `Adult`, then
  nhentai's content tags, most used first. A gallery in the Non-H category gets `Adult` but not
  `Hentai`.
- **Language** comes from the language tags; "translated", "rewrite", "speechless" and "text
  cleaned" are left out, and a translation that is also tagged Japanese gets the translation's
  language.
- **Page count** is the gallery's number of pages; **published** is the year it was uploaded to
  nhentai, which is not always the year the work came out.
- **Cover**: a lookup gives the first page at full size, which is what nhentai shows as the cover;
  a search hit gives nhentai's thumbnail, the only image in a search answer. The image hosts come
  from nhentai's `/api/v2/cdn` list, as its docs ask, and both load without cookies or a referer.
- **Medium** is always `comic`. An `audiobook` search answers `[]`.

Known gaps: no description, ISBN, series or rating, since nhentai has none of these as data
(favourites are a count, not a rating), and no translator, whose field nhentai leaves empty. Search hits have no year and a small cover,
because nhentai's search answer has neither; look a gallery up by id for both.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real nhentai API answers captured on 2026-12-16: the search
`witcher language:english` sorted by popularity (one of its five hits taken out), the tags behind
it, the CDN list and two galleries. They were chosen for tags that involve adults only.
