# BnF metadata provider for BookOrbit

A [BookOrbit](https://github.com/bookorbit/bookorbit) external metadata provider for the
[Bibliothèque nationale de France](https://catalogue.bnf.fr) general catalogue, France's national
library and legal-deposit record of everything published in France.

It reads the catalogue's public [SRU API](https://api.bnf.fr/fr/api-sru-catalogue-general) in
UNIMARC and needs no key.

## What it covers

French-language books, and anything else held by the BnF:

- title and subtitle, authors (translators and illustrators are left out), publisher, year,
  language, page count, ISBN-13 and ISBN-10
- the summary, when the record has one (mostly recent editions)
- subject headings as genres
- series and volume number, for real series only: the BnF records publisher collections
  (Folio, Pocket, Le Livre de Poche...) in the same fields, so a series is kept only when the record
  numbers the volume (`200$h`), the number is spelled out (« tome 2 », « année 1 ») or the series
  name is part of the title
- the cover, for records with an ISBN, from the catalogue's cover service

Search uses the ISBN when BookOrbit sends one (both the 13- and 10-digit forms, as the catalogue
often indexes only one), and title plus author otherwise. Exact titles come first, with a
preference for French, recent editions with an ISBN and a summary.

### Known gaps

- The BnF catalogues editions, mostly print. A title search can return a different edition than
  your file (another publisher, a paperback, an omnibus); prefer ISBN matches.
- Summaries are far less common than on commercial sources; the BnF is best for publisher, date,
  ISBN and contributors.
- No ratings.

## Run it

```yaml
services:
  bnf:
    image: ghcr.io/bookorbit/bnf-provider:0.1.1
    restart: unless-stopped
```

Run it on the same Docker network as BookOrbit, then in BookOrbit open **Settings > Metadata >
Providers > External providers > Add provider** and enter `http://bnf:8080`. Allow private
addresses for it, since it runs on your own network.

| Variable          | Default | |
|-------------------|---------|---|
| `PORT`            | `8080`  | Port to listen on |
| `MIN_INTERVAL_MS` | `1000`  | Minimum time between two calls to the BnF, also announced to BookOrbit |
| `AUTH_TOKEN`      | unset   | When set, requests must carry it as `Authorization` (bare or `Bearer <token>`); enter the same value in BookOrbit |

## What it sends to the BnF

The title, author and ISBN of each book BookOrbit asks about, as an SRU query to
`catalogue.bnf.fr`. Nothing else, and it logs only failures, never the titles looked up.

## Develop

```bash
cd providers/bnf
npm test
npm start
```

With the provider running, run `go run . -url http://localhost:8080 -query "Le Petit Prince"`
from the repository's `conformance/` directory.

For releases, bump `VERSION` in `server.mjs` and `version` in `package.json`, then use the
`bnf-v<version>` tag described in the [repository release guide](../../README.md#releasing-a-provider).

## License

[MIT](LICENSE) for this code. The provider was originally developed by
[WaBiiZ](https://github.com/WaBiiZ/bookorbit-bnf-provider). Catalogue data belongs to the BnF; see the
[API terms](https://api.bnf.fr/fr/api-sru-catalogue-general) for reuse.
