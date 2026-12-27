# AudiobookDB metadata provider

BookOrbit audiobook metadata from [AudiobookDB](https://audiobookdb.org), read from its public API. It runs beside BookOrbit as a small container.

Rust: axum, tokio, reqwest with rustls, serde, serde_json and httpdate. The image is a static musl binary on `scratch` and runs as a non-root user.

## Run

Beside BookOrbit, on the same Docker network:

```yaml
services:
  audiobookdb:
    image: ghcr.io/bookorbit/audiobookdb-provider:0.1.0
    restart: unless-stopped
    environment:
      AUDIOBOOKDB_API_KEY: "${AUDIOBOOKDB_API_KEY:?set AUDIOBOOKDB_API_KEY}"
      # AUDIOBOOKDB_BASE_URL defaults to https://api.audiobookdb.org/api
```

Then add `http://audiobookdb:8080` in BookOrbit under **Settings > Metadata > Providers > External providers**. The [BookOrbit guide](https://github.com/bookorbit/bookorbit/blob/main/docs/METADATA_PROVIDERS.md) has the full steps.

Use your own AudiobookDB API key. This connector does not proxy or share keys or requests. Read AudiobookDB's [community connector terms](https://audiobookdb.org/terms#community-connectors) and [API guide](https://audiobookdb.org/docs). Descriptions and author bios remain AudiobookDB content. Cover art, reader data and third-party ratings remain subject to their respective rights holders; see [Licensing and Bulk Use](https://audiobookdb.org/docs#licensing-and-bulk-use).

To build it yourself: `docker build -t audiobookdb-provider .`, or with a Rust toolchain, `cargo run --release`.

| Variable | Default | |
|---|---|---|
| `AUDIOBOOKDB_API_KEY` | required | Sent to AudiobookDB as `X-API-Key`. Surrounding whitespace is trimmed. A missing key, or a key containing whitespace or control characters, stops startup with a clear error |
| `AUDIOBOOKDB_BASE_URL` | `https://api.audiobookdb.org/api` | AudiobookDB API base URL without a trailing slash. Must use `http` or `https` |
| `AUTH_TOKEN` | unset | When set, `/search` and `/book/{id}` require this exact `Authorization` header. `/provider/info` stays open. Sets `authenticationRequired` to `true` |
| `PORT` | `8080` | |

The provider checks the configured key against `GET /auth/quota` before it serves catalog data and caches a successful check. The check requires status `200` and an API-key quota response (`scope: api_key`); when the response includes `grantedScopes`, both `catalog:read` and `catalog:search` must be present. A legacy key whose quota response omits `grantedScopes` is accepted after the `200`. A failed check is retried on later catalog requests. The provider logs the reason without the key and answers catalog requests with `502`, or `429` when the quota check is throttled, until a check succeeds. It never serves catalog data without a successful check.

AudiobookDB calls share one serial queue with at least 300 ms between call starts. An upstream `429 Retry-After` pauses queued requests for at most 24 hours and returns the remaining wait without another upstream call. The provider does not retry failed AudiobookDB calls.

AudiobookDB answers a merged book or release with a redirect to the one that survived. The provider takes only the new id from it and asks for that on the configured base URL, so the API key never follows a redirect anywhere else.

## What the provider sends to AudiobookDB

- Title searches send the title to `POST /search`, and the author is matched locally against Author credits. When none of the ten books found is by that author, one more search sends the title and author together.
- Exact ISBN searches send the ISBN to `GET /releases?isbn=...`. When an ISBN is present, the provider does not also run a title search.
- Exact ASIN searches validate a 10-character ASCII alphanumeric ASIN, uppercase it, and send it to `GET /audiobooks/external/audible/{asin}`. When an ASIN is present, it takes priority over ISBN and title search and never falls back to them. The provider returns only the release named by the response's `matchedReleaseId`; a `404`, a missing or mismatched `matchedReleaseId`, or a hidden book or release returns no matches.
- Book and release lookups send AudiobookDB book and release ids.
- Every request carries the configured `X-API-Key`, a fixed `User-Agent`, and `Accept: application/json`.

The provider stores nothing. It sends AudiobookDB only the configured API key and the search or lookup details listed above, plus the fixed `User-Agent` and `Accept` headers.

## Endpoints

| Route | |
|---|---|
| `GET /provider/info` | Key `audiobookdb`, media `audiobook`, lookup, ISBN, limit and ASIN search params, a one-call-at-a-time `rateLimit`, the AudiobookDB icon, and the record link template |
| `GET /search?query=&author=&isbn=&asin=&limit=` | `limit` defaults to 5, minimum 1, maximum 50, and caps the releases returned. The provider hydrates at most five books, and an ISBN search returns at most five releases. `asin` is an exact lookup that returns at most one matched release and never falls back to title, author or ISBN search |
| `GET /book/{id}` | A 12-character AudiobookDB release id |

Status codes: `400` when `query`, `isbn` and `asin` are all empty, `401` for a wrong `AUTH_TOKEN`, `404` for an unknown, invalid, hidden or absent release, `429` with `Retry-After` when AudiobookDB throttles, and `502` when AudiobookDB fails, times out, returns bad JSON, or rejects the configured API key. A search where only some records could be fetched carries `"partial": true`.

Exact refresh works through `/book/{id}`. Every search record carries its chosen AudiobookDB release id as `providerId`, and `/book/{id}` returns only that release. A merged release answers as the one that survived the merge, with its new id. If the requested release is missing, hidden, or no longer listed on its parent book, `/book/{id}` returns `404` and never substitutes a sibling release. In BookOrbit's existing-provider-IDs-only mode that leaves no candidate; standard mode may retry title search.

## Mapping

- **One record per release.** A book can have several releases. The provider emits one `audiobook` record per non-hidden release, in API order, with the release id as `providerId`. Hidden books and releases are skipped.
- **Authors:** a search for an author ignores accents, punctuation and word order, and accepts initials or part of the name. A credit that carries another role, such as `- producer`, is left out unless it is the only name.
- **Series:** every distinct series title is preserved in order. `sequence` preserves the validated position text (whole or decimal numbers up to 20 characters), preferring `position.label`, then `position.value`, then `ordinal`. Ranges and labels are omitted. BookOrbit reads the first series entry for its `seriesName` and `seriesIndex`.
- **Subtitle:** the book-level subtitle is used; release-specific subtitles are not mapped.
- **Language:** AudiobookDB language names are mapped to ISO 639-1 codes (for example `English` to `en`); unknown names are omitted.
- **Description** is plain text. HTML tags, script and style blocks are removed, entities are decoded, paragraph breaks are kept, and output is truncated to 50,000 characters.
- **Publisher** joins distinct publisher credits, preferring `creditedName` over `name`, with `", "`. The release publisher field is a fallback.
- **Dates and runtime:** `releaseDate` becomes `YYYY-MM-DD` and `publishedYear` only when the date is real. `duration` becomes whole seconds from a number or from `HH:MM:SS` or `MM:SS`.
- **ISBNs** are stripped of spaces and hyphens. ISBN-10 and ISBN-13 check digits are verified, and only the matching field is emitted.
- **Covers:** the first usable image comes from the release images, then the book cover, then the book images. `sourceUrl` is preferred when it is an `http(s)` URL, and its original dimensions are reported. Otherwise the image URL is used, with `/detail.jpg` appended when its path has no jpg, jpeg, png or webp suffix; derivative dimensions are omitted.
- **Abridged:** copied when AudiobookDB sends a JSON boolean.

## BookOrbit setup

1. Turn on **Allow private address** for this provider.
2. Save, then choose **Test**.
3. Enable the provider.
4. Optional: use it in field rules under **Settings > Metadata > Field Rules**, or choose **Use in field rules**.

## Authentication

`AUTH_TOKEN` guards inbound requests to `/search` and `/book/{id}`. The provider compares the whole `Authorization` header in constant time. `/provider/info` is always unauthenticated. `AUTH_TOKEN` only protects BookOrbit's calls to this container. The outbound AudiobookDB key is a separate credential and is never logged.

## Known contract gaps

- Stored release-id lookup works through `/book/{id}`, so BookOrbit can refresh an existing AudiobookDB match without a title search. Exact ASIN matching uses AudiobookDB's Audible ASIN endpoint through `/search?asin=...`; BookOrbit does not yet send stored ASINs or provider IDs to external searches ([#2744](https://github.com/bookorbit/bookorbit/issues/2744)).
- The external contract does not yet accept other-provider IDs ([#2745](https://github.com/bookorbit/bookorbit/issues/2745)), per-source community ratings ([#2746](https://github.com/bookorbit/bookorbit/issues/2746)), or tags, original publication year, and series book counts ([#2747](https://github.com/bookorbit/bookorbit/issues/2747)).
- External providers cannot yet enrich author metadata ([#2657](https://github.com/bookorbit/bookorbit/issues/2657)).
- BookOrbit 3.13.0 and earlier drop `abridged` from external providers ([#2748](https://github.com/bookorbit/bookorbit/issues/2748)).
- Release-specific subtitles are not mapped.
- The provider serves audiobooks only. A request with `mediaType=book` still receives audiobook releases.

## Test

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Or in a container, with no local toolchain:

```bash
docker run --rm -v "$PWD":/src -w /src rust:1.90-alpine sh -c 'apk add --no-cache musl-dev && cargo test'
```

The fixtures in `testdata/` are trimmed from real AudiobookDB answers captured on 2026-12-22. The description text is a short synthetic value so the fixture does not redistribute third-party copy. Tests use a local mock upstream server and make no live network calls.
