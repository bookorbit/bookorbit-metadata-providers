# Atsumaru metadata provider

BookOrbit metadata from [Atsumaru](https://atsu.moe) (atsu.moe), a manga, manhwa, manhua and light
novel reading site with about 42,000 series. The provider reads only the site's catalogue: titles,
creators, synopses, genres, ratings and volume covers. It never fetches chapters or pages. It runs
beside BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde and regex. The image is a static musl binary on
`scratch`; rustls carries its own root certificates, so there is nothing else in it.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  atsumoe:
    image: ghcr.io/bookorbit/atsumoe-provider:0.1.0
    restart: unless-stopped
```

Then add `http://atsumoe:8080` in BookOrbit under **Settings > Metadata > Providers > External
providers**; the [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md)
has the steps. To build it yourself: `docker build -t atsumoe-provider .`, or with a Rust toolchain,
`cargo run --release`.

| Variable | Default | |
|---|---|---|
| `PORT` | `8080` | |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header |
| `ATSUMOE_SITE` | `https://atsu.moe` | Where requests go, for a local test server. Record links always point at atsu.moe |
| `USER_AGENT` | `bookorbit-atsumoe-provider/<version>` | |
| `MIN_INTERVAL_MS` | `500` | Gap between the starts of two requests to the site, also announced to BookOrbit |
| `MAX_CONCURRENCY` | `2` | Requests to the site at once, also announced to BookOrbit |
| `EXCLUDE_ADULT` | `false` | `true` leaves out works the site flags as 18+, in search and lookup |

The site needs no account or API key and answers plain requests with the provider's own
`User-Agent`. It publishes no rate limits; the defaults keep to about two requests a second. A
caller that would wait more than 15 seconds for its turn gets `429` with `Retry-After` instead.

A search is one request, plus one for the best match's volume list when the query names a volume,
plus one a day for the genre names. A lookup is one request, two for a volume.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `atsumoe`, media `book` and `comic`, lookup, a `rateLimit` from the variables above, portrait covers |
| `GET /search?query=&author=&mediaType=&limit=` | `limit` defaults to 5, at most 20. `mediaType=audiobook` answers no matches |
| `GET /book/{id}` | An Atsumaru series id (`CM0wz`), or one volume of it (`CM0wzv3`) |

Status codes: `400` no query, `401` bad token, `404` unknown id (or an adult work with
`EXCLUDE_ADULT`), `429` with `Retry-After` when the site throttles or the queue is long, `502` when
the site fails or answers something other than JSON, such as a bot check page.

## Mapping

- **Sources:** search uses the site's own search index (`/collections/manga/documents/search`, the
  call its search box makes, with the same field weights: title, English title, other names,
  authors). A lookup reads the series page (`/api/manga/page`) and, for a volume, the volume list
  (`/api/volumes`). Genre names come from `/api/explore/availableFilters`, fetched once a day;
  if that fails, searches go on without genres.
- **One record per series.** A volume in the query ("Berserk Vol. 3", "Berserk v03", "One Piece
  #5") is taken off before searching and returned as the series position. The best match then gets
  that volume's own cover, its title as `subtitle` ("Volume 2 - Chainsaw vs. Bat" gives "Chainsaw vs.
  Bat"), and its ISBN and year when the site has them. Other matches keep the series cover. A bare
  trailing number stays in the title ("Mob Psycho 100").
- **Ids** are the site's series id, with `v` and the volume for a volume (`CM0wzv3`), so looking one
  up again answers that volume. Site ids are four or five characters, so the id is read as series
  plus volume first; if no such series exists, the whole id is tried as a series of its own. Records
  carry the series' page as `url` (`/manga/<id>`, or `/novel/<id>` for novels).
- **Medium:** `book` for a series the site files as a novel, else `comic` (manga, manhwa, manhua,
  OEL, doujinshi).
- **Title** is the site's English title when it has one, else its main title, written as a shelf
  would ("BERSERK" is "Berserk", "SPY×FAMILY" is "Spy x Family"). With a volume: "Berserk, Vol. 3".
  The romaji, native and other alternative titles are used for matching, not returned: the contract
  has no field for them.
- **Matching:** the asked-for author's series first, then one of whose names (any language) is
  exactly the query, then the site's order. The site forgives typos, so a series none of whose names
  shares a word with the query is left out.
- **Authors** are every credited creator, story before art, given name first ("MIURA Kentaro" is
  "Kentaro Miura"). Search results come from the index, which keeps no roles; there the site's order
  is kept, which usually lists story credits first too.
- **Published year** is the series' first release, so it is given for the series and volume 1
  only, unless the site has a date for that volume.
- **Rating** is the site's 10-point score on a 5-point scale. There is no vote count.
- **Description** is the synopsis as plain text; Markdown is stripped.
- **Genres** are the site's genres. A work the site flags as 18+ always carries `Adult`, so a user
  can tell, besides the site's own `Hentai` or `Smut` where given. **Tags** (lookup only) are the
  themes the site weighs as defining or core, without spoilers; the rest of its several hundred are
  left out.
- **Cover** is the series poster on `cdn.atsu.moe`, which serves it without cookies or a referer.
  A volume cover is the CDN's large rendition; the site's AVIF ones are swapped for the WebP the CDN
  keeps beside them, as the site itself does.
- **Adult works** are included by default, as on the site with its adult mode on. `EXCLUDE_ADULT=true`
  leaves them out of searches and makes their lookups `404`.

Known gaps: no publisher, page count or language, and no ISBN search, since the site has none of
these. Volume ISBNs and dates exist for few series; most volumes have only a cover, which is often
the Japanese edition's. Publication status (ongoing, completed) is not returned: the contract has no
field for it.

## Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are real atsu.moe answers captured on 2026-12-16: a search for
"Berserk" (one adult hit removed), an empty search, Berserk's series page cut down to the fields the
provider reads (and its 313 theme tags to the 85 that cover the weight and spoiler cases, without
the content-warning ones), its volume list without image hashes, the genre list without the tags, and the
answer for an unknown id. The server tests run against a fake site serving them; the adult and
volume-like-id cases reuse Berserk's page with its id or adult flag changed.
