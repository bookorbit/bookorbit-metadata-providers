# BookOrbit Kakao Book Metadata Provider

[English](README.md) | [한국어](README.ko.md)

A Rust-based BookOrbit external metadata provider using Kakao's Daum Book Search API (`GET https://dapi.kakao.com/v3/search/book`).

## API lifecycle notice

Kakao has announced that the Daum Search APIs will stop accepting new use on **2027-01-02 00:00 KST** and will be discontinued on **2027-04-02 00:00 KST**. Only existing apps receive the transition period before shutdown. Do not deploy this provider for a new integration. Existing users should migrate to another metadata source before the shutdown date.

The notice covers web, video, image, blog, book and cafe search APIs. This provider uses the Daum Book Search API. Kakao defines an existing app as one with a call to a covered API during the six months before the new-use cutoff (2026-07-02 through 2027-01-01). All dates are Korea Standard Time.

## Run

```yaml
services:
  kakao:
    build: .
    restart: unless-stopped
    environment:
      KAKAO_REST_API_KEY: ${KAKAO_REST_API_KEY}
      # Optional: upstream API endpoint override (defaults to Kakao's production endpoint)
      # KAKAO_API_BASE_URL: https://dapi.kakao.com/v3/search/book
      # Maximum upstream request start rate; default 2 requests/second (0 disables pacing)
      # REQUESTS_PER_SECOND: 2
      # Maximum concurrent upstream HTTP requests (default 2, minimum 1)
      # MAX_INFLIGHT_REQUESTS: 2
      # Optional provider-side auth token:
      # AUTH_TOKEN: ${BOOKORBIT_PROVIDER_TOKEN}
```

Set `KAKAO_REST_API_KEY` to a valid Kakao REST API key. Add `http://kakao:8080` in BookOrbit under **Settings > Metadata > Providers > External providers**.

Build and run locally:

```bash
cargo run --release
cargo test
cargo clippy --all-targets -- -D warnings
```

## Configuration

| Variable                | Default                                 | Description                                                                                                           |
| ----------------------- | --------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `PORT`                  | `8080`                                  | HTTP server port                                                                                                      |
| `KAKAO_REST_API_KEY`    | Required                                | Kakao REST API key; sent as `Authorization: KakaoAK <key>`                                                            |
| `AUTH_TOKEN`            | Unset                                   | Optional token required in the provider endpoint's `Authorization` header                                             |
| `USER_AGENT`            | `bookorbit-kakao-provider/<version>`    | Outbound HTTP User-Agent                                                                                              |
| `KAKAO_API_BASE_URL`    | `https://dapi.kakao.com/v3/search/book` | Kakao API endpoint. Override to use a compatible proxy or local mock server.                                          |
| `REQUESTS_PER_SECOND`   | `2`                                     | Maximum upstream request start rate shared by search requests. `1` means one request per second; `0` disables pacing. |
| `MAX_INFLIGHT_REQUESTS` | `2`                                     | Maximum concurrent upstream HTTP requests. Values below 1 are normalized to 1.                                        |

Never expose the Kakao REST API key to BookOrbit clients or log it.

## Endpoints

| Route                                                   | Description                                             |
| ------------------------------------------------------- | ------------------------------------------------------- |
| `GET /provider/info`                                    | Provider metadata and supported fields                  |
| `GET /search?query=&limit=&author=&target=&sort=&page=` | Search books                                            |
| `GET /search?isbn=`                                     | Search by ISBN (`target=isbn` is applied automatically) |
| `GET /book/{id}`                                        | Retrieve a book by ISBN                                 |

`limit` defaults to 5 and is capped at 20. `target` accepts `title`, `isbn`, `publisher` or `person`; `sort` accepts `accuracy` or `latest`; `page` is clamped to Kakao's supported range of 1–50. When `isbn` is supplied, it takes precedence over `query`. Kakao's `size` is set from the provider result limit.

## Metadata mapping

| BookOrbit field     | Kakao field          | Notes                                                              |
| ------------------- | -------------------- | ------------------------------------------------------------------ |
| `title`             | `title`              | Book title                                                         |
| `description`       | `contents`           | Description                                                        |
| `url`               | `url`                | Daum book detail URL                                               |
| `authors`           | `authors`            | Authors only; translators remain separate in the upstream response |
| `publisher`         | `publisher`          | Publisher name                                                     |
| `publishedDate`     | `datetime`           | ISO 8601 timestamp converted to `YYYY-MM-DD`                       |
| `publishedYear`     | `datetime`           | First four digits of the publication date                          |
| `cover`             | `thumbnail`          | Largest cover URL extracted from the thumbnail `fname` parameter   |
| `isbn13` / `isbn10` | `isbn`               | Split into ISBN-13 and ISBN-10 when present                        |
| `providerId`        | `isbn13` or `isbn10` | ISBN-13 is preferred; records without an ISBN are omitted          |

Series and genres are not populated because the documented Kakao response does not provide reliable fields for them. Price, sale price, translators and status are available upstream but are not part of the current BookOrbit metadata struct.

Kakao only supports the book media type. Although manga may appear in search results, Kakao does not provide a separate media type or distinguishing data for manga. Therefore, all search results, including manga, are classified as book. Additionally, languageCode is omitted because language information for individual editions is not provided.

## Lookup behavior and limitations

Kakao does not expose a dedicated lookup-by-ID endpoint. The provider uses ISBN-13 (falling back to ISBN-10) as the permanent `providerId`, then resolves `/book/{id}` through an ISBN-targeted search. Records without an ISBN are omitted, so lookup works after provider restarts without an in-memory cache.

The provider makes one Kakao request per search. It accepts `page` but does not automatically fetch multiple pages. Author matches are ranked first within the returned page because Kakao does not offer a separate `author` request parameter.

Kakao's `contents` field is a short snippet (about 250 characters) and may end mid-sentence. Records without ISBN are intentionally omitted. `status` values are display text and may change. Duplicate editions may be returned as separate results. API quotas and availability are controlled by Kakao.

## Tests

Tests cover the provider HTTP route through a local mock upstream server, captured response fixtures, response mapping and upstream error translation. No test calls Kakao's production API. Run them with `cargo test`.

The client spaces upstream request starts using `REQUESTS_PER_SECOND`; the default is 2 requests/second (500 ms between starts). `MAX_INFLIGHT_REQUESTS` separately caps simultaneously in-flight HTTP requests (default 2).
