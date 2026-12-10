# Romance.io metadata provider

BookOrbit metadata from [Romance.io](https://www.romance.io), including community topics,
community ratings and the site's steam/spice level. It runs beside BookOrbit as a small container.

The spice value is returned as the first genre in the form
`Spice: 3/5 - Open door`. BookOrbit does not currently have a dedicated spice field, so this keeps
the value available to field rules, filters and book details without changing the provider contract.

## Run

```yaml
services:
  romanceio:
    image: ghcr.io/bookorbit/romanceio-provider:0.1.1
    restart: unless-stopped
```

Add an external metadata provider in BookOrbit with the address `http://romanceio:8080`.

Every request is read-only. A search sends the title and author to Romance.io, then reads up to five
book pages by default to collect topics and spice data. Calls are serialized and start at least one
second apart. Romance.io may place direct requests behind a Cloudflare challenge. By default the
provider returns an upstream failure so BookOrbit can use its cache instead of treating the
failure as an empty search.

### Optional browser transport

For deployments with authorization from Romance.io to access metadata programmatically, an existing
FlareSolverr service can be configured as a browser transport. The provider initially uses direct
HTTP; only an explicit Cloudflare challenge enables the configured browser transport. Ordinary
403 responses are not retried through it. It does not guarantee that a challenge can be completed.

#### Docker Compose example

This example runs both services alongside an existing BookOrbit installation. Create a shared
Docker network once:

```bash
docker network create bookorbit-providers
```

Save the following as `compose.yaml` in a separate provider directory:

```yaml
services:
  romanceio:
    image: ghcr.io/bookorbit/romanceio-provider:0.1.1
    restart: unless-stopped
    environment:
      FLARESOLVERR_URL: http://flaresolverr:8191
      FLARESOLVERR_SESSION: bookorbit-romanceio
    networks:
      - bookorbit-providers
      - romanceio-resolver

  flaresolverr:
    image: ghcr.io/flaresolverr/flaresolverr:latest
    restart: unless-stopped
    environment:
      LOG_LEVEL: info
    networks:
      - romanceio-resolver

networks:
  bookorbit-providers:
    external: true
  romanceio-resolver:
    driver: bridge
```

In your existing BookOrbit Compose file, add `bookorbit-providers` to the BookOrbit application's
`networks` list, preserving every existing network (including `default` if previously implicit).
Also add this entry to its top-level `networks` section:

```yaml
networks:
  bookorbit-providers:
    external: true
```

Alternatively, reuse an existing shared Docker network by replacing `bookorbit-providers` with
its name in the provider Compose file. The database does not need to join the provider network.
Apply the BookOrbit Compose changes with `docker compose up -d` from its project directory, then
run `docker compose up -d` from the provider directory.

In BookOrbit, add or edit the Romance.io external metadata provider:

- Provider URL: `http://romanceio:8080`
- Timeout: **30 seconds** (the current maximum)
- Authorization: leave empty unless `AUTH_TOKEN` is configured on the provider.

Docker DNS resolves the service names across the shared networks. BookOrbit contacts Romance.io's
provider, which contacts FlareSolverr at `http://flaresolverr:8191` when needed. The resolver is
reachable only on its dedicated network, which retains outbound internet access; neither service
needs published host ports.

The initial browser request may exceed BookOrbit's default 10-second timeout. The provider retains its 25-second overall request timeout;
browser searches stop fetching detail pages after 23 seconds and return partial metadata when
necessary. FlareSolverr does not reliably expose upstream HTTP status codes, so the direct
transport's HTTP 429 handling cannot be guaranteed on the browser path. Browser sessions are
reused with a 15-minute rotation interval; use a distinct session name per provider deployment.
The provider never sends its AUTH_TOKEN to Romance.io or the resolver.

## Settings

| Variable | Default | Purpose |
|---|---|---|
| `PORT` | `8080` | Listening port |
| `AUTH_TOKEN` | empty | Exact value required in the `Authorization` header when set |
| `USER_AGENT` | BookOrbit provider identifier | User agent sent to Romance.io for direct requests |
| `FLARESOLVERR_URL` | empty | Optional browser service base URL (without `/v1`) |
| `FLARESOLVERR_SESSION` | `bookorbit-romanceio` | Browser session name, unique per deployment |

`ROMANCEIO_SITE` is available only for tests and local troubleshooting against a compatible mirror.

## Endpoints

- `GET /provider/info`
- `GET /search?query=Pride%20and%20Prejudice&author=Jane%20Austen&limit=5`
- `GET /book/5484ecd47a5936fb0405756c`

The permanent provider id is Romance.io's 24-character book id. Lookup uses the stable
`/books/{id}` redirect, so ids remain valid when a title or author slug changes.

## Mapping

| Romance.io | BookOrbit |
|---|---|
| Book id | Provider id |
| Title, authors and blurb | Title, authors and description |
| Cover image | Cover |
| Published date | Published date and year |
| Page count and language | Page count and language |
| Series and book number | Series name and index |
| Community topics | Genres |
| Steam/spice level and label | `Spice: N/5 - label` genre |
| Community score and vote count | Community rating and count |

Romance.io records works rather than individual ISBN editions, so ISBN, publisher and edition-specific
format data are not returned. Audiobooks mentioned as a topic remain the same work record and are not
offered as separate audiobook matches.

## Verify

Tests use trimmed real response shapes and do not call Romance.io.

```bash
docker run --rm -v "$PWD":/src -v mb-cargo-registry:/usr/local/cargo/registry -w /src \
  rust:1.90-alpine sh -c 'apk add --no-cache musl-dev >/dev/null; rustup component add rustfmt clippy >/dev/null; cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test'
```
