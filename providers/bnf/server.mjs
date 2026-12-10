// Fournisseur de métadonnées BnF pour BookOrbit (contrat « external HTTP provider »).
// Source : API SRU du catalogue général de la BnF, format UNIMARC (unimarcXchange).
import http from 'node:http';

const PORT = Number(process.env.PORT || 8080);
const SRU = 'https://catalogue.bnf.fr/api/SRU';
const UA = 'BookOrbit-BnF-provider/1.0';
const VERSION = '0.1.1';
const AUTH_TOKEN = process.env.AUTH_TOKEN || '';
const MIN_INTERVAL = Number(process.env.MIN_INTERVAL_MS || 1000);

// ---------- appels BnF, sérialisés et espacés ----------
let chain = Promise.resolve();
let last = 0;
function sru(query, max = 10) {
  const run = async () => {
    const wait = last + MIN_INTERVAL - Date.now();
    if (wait > 0) await new Promise(r => setTimeout(r, wait));
    last = Date.now();
    const url = `${SRU}?version=1.2&operation=searchRetrieve&recordSchema=unimarcXchange` +
      `&maximumRecords=${max}&query=${encodeURIComponent(query)}`;
    const res = await fetch(url, { headers: { 'User-Agent': UA }, signal: AbortSignal.timeout(25000) });
    if (res.status === 429 || res.status === 503) { const e = new Error('throttled'); e.throttled = true; throw e; }
    if (!res.ok) throw new Error(`BnF HTTP ${res.status}`);
    const xml = await res.text();
    if (/<(?:[\w.-]+:)?diagnostic\b/i.test(xml)) throw new Error('BnF SRU diagnostic');
    const count = xml.match(/<(?:[\w.-]+:)?numberOfRecords>(\d+)<\//)?.[1];
    const records = parseRecords(xml);
    if (count === undefined || (Number(count) === 0) !== (records.length === 0)) {
      throw new Error('Invalid BnF SRU response');
    }
    return records;
  };
  const p = chain.then(run, run);
  chain = p.catch(() => {});
  return p;
}

// ---------- lecture UNIMARC ----------
const ent = s => s.replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&apos;/g, "'")
  .replace(/&#(\d+);/g, (_, n) => String.fromCodePoint(+n)).replace(/&#x([0-9a-f]+);/gi, (_, n) => String.fromCodePoint(parseInt(n, 16)))
  .replace(/&amp;/g, '&');
// la BnF entoure les articles non classants de caractères de contrôle (\x88 \x89 / ¬ ...)
const clean = s => ent(s).replace(/[\u0088\u0089\u0098\u009c]/g, '').replace(/\s+/g, ' ').trim();

export function parseRecords(xml) {
  const out = [];
  for (const m of xml.matchAll(/<mxc:record\b[^>]*id="([^"]+)"[^>]*>([\s\S]*?)<\/mxc:record>/g)) {
    const id = m[1], body = m[2];
    const leader = (body.match(/<mxc:leader>([^<]*)</) || [])[1] || '';
    const fields = [];
    for (const f of body.matchAll(/<mxc:datafield tag="(\d+)" ind1="(.)" ind2="(.)">([\s\S]*?)<\/mxc:datafield>/g)) {
      const subs = [...f[4].matchAll(/<mxc:subfield code="(.)">([\s\S]*?)<\/mxc:subfield>/g)].map(s => [s[1], clean(s[2])]);
      fields.push({ tag: f[1], ind1: f[2], ind2: f[3], subs });
    }
    out.push({ id, leader, fields });
  }
  return out;
}
const all = (r, tag) => r.fields.filter(f => f.tag === tag);
const sub = (f, c) => (f?.subs.find(s => s[0] === c) || [])[1];
const subs = (f, c) => f ? f.subs.filter(s => s[0] === c).map(s => s[1]) : [];

const LANG = { fre: 'fr', eng: 'en', ger: 'de', spa: 'es', ita: 'it', por: 'pt', dut: 'nl', jpn: 'ja', rus: 'ru', lat: 'la' };
// codes fonction UNIMARC : 070 auteur, 340 éditeur scientifique, 440 illustrateur, 730 traducteur
const AUTHOR_ROLES = new Set(['070', '', '010', '080', '100', '651']);

function name(f) {
  const nom = sub(f, 'a'), prenom = sub(f, 'b');
  return prenom ? `${prenom} ${nom}` : nom;
}

export function toRecord(r) {
  if (r.leader[6] !== 'a' || r.leader[7] !== 'm') return null;
  const t = all(r, '200')[0];
  if (!t) return null;
  let title = sub(t, 'a') || '';
  const partNum = subs(t, 'h'), partName = subs(t, 'i');
  const subtitle = subs(t, 'e').join(' : ') || undefined;
  if (partName.length) title = `${title}. ${partName.join('. ')}`;

  const authors = [];
  for (const tag of ['700', '701', '710', '711']) for (const f of all(r, tag)) {
    const role = sub(f, '4') || '';
    if (AUTHOR_ROLES.has(role)) { const n = name(f); if (n && !authors.includes(n)) authors.push(n); }
  }
  if (!authors.length) { const fa = sub(t, 'f'); if (fa) authors.push(...fa.split(/\s*[;,]\s*|\s+et\s+/).filter(Boolean)); }

  const pubF = all(r, '214').find(f => sub(f, 'c')) || all(r, '210')[0];
  const publisher = sub(pubF, 'c');
  const dateStr = sub(pubF, 'd') || (sub(all(r, '100')[0], 'a') || '').slice(9, 13);
  const year = Number((dateStr || '').match(/\d{4}/)?.[0]) || undefined;

  const isbns = all(r, '010').map(f => sub(f, 'a')).filter(Boolean).map(s => s.replace(/[^0-9Xx]/g, ''));
  const isbn13 = isbns.find(s => s.length === 13), isbn10 = isbns.find(s => s.length === 10);

  const pagesM = (sub(all(r, '215')[0], 'a') || '').match(/(\d+)\s*(?:p\.|pages)/);
  const description = all(r, '330').map(f => sub(f, 'a')).filter(Boolean).join('\n\n') || undefined;
  const lang = sub(all(r, '101')[0], 'a');

  // 225/461 = souvent une collection d'éditeur (Folio, Pocket...). On ne garde une série que si
  // la notice porte un numéro de tome (200$h), si le numéro est explicite (« tome 2 », « année 1 »...)
  // ou si le nom de la série figure dans le titre.
  const series = [];
  const tome = (partNum[0] || '').match(/\d+(?:[.,]\d+)?/)?.[0];
  const titleW = new Set(words(sub(t, 'a') || ''));
  const cands = [...all(r, '461').map(f => [sub(f, 't'), sub(f, 'v')]), ...all(r, '225').map(f => [sub(f, 'a'), sub(f, 'v')])]
    .filter(c => c[0]);
  for (const [name, v] of cands) {
    if (series.some(x => x.series === name)) continue;
    const num = (v || '').match(/\d+(?:[.,]\d+)?/)?.[0];
    const explicit = /\b(t\.|tome|vol|livre|ann[ée]e|[ée]pisode|partie|cycle|saison|book)\b/i.test(v || '');
    const nw = words(name);
    const inTitle = nw.length > 0 && nw.every(w => titleW.has(w));
    if (tome || explicit || inTitle) {
      const seq = (tome && !num) ? tome : num;
      series.push(seq ? { series: name, sequence: seq.replace(',', '.') } : { series: name });
    }
  }
  if (!series.length && tome && partName.length) series.push({ series: sub(t, 'a'), sequence: tome.replace(',', '.') });

  const genres = [];
  for (const tag of ['606', '608', '610']) for (const f of all(r, tag)) {
    const g = sub(f, 'a'); if (g && !genres.includes(g)) genres.push(g);
  }

  const rec = {
    providerId: r.id.replace('ark:/12148/', ''),
    title, subtitle, authors, description, publisher,
    publishedYear: year && year >= 1000 && year <= 2200 ? String(year) : undefined,
    languageCode: LANG[lang] || undefined,
    pages: pagesM ? Number(pagesM[1]) : undefined,
    isbn13, isbn10,
    genres: genres.length ? genres.slice(0, 10) : undefined,
    series: series.length ? series : undefined,
    url: `https://catalogue.bnf.fr/${r.id}`,
    mediaType: 'book',
  };
  if (isbn13 || isbn10) {
    rec.cover = `https://catalogue.bnf.fr/couverture?appName=NE&idArk=${encodeURIComponent(r.id)}&couverture=1`;
  }
  for (const k of Object.keys(rec)) if (rec[k] === undefined) delete rec[k];
  return rec;
}

// ---------- recherche ----------
const q = s => `"${String(s).replace(/["\\]/g, ' ').replace(/\s+/g, ' ').trim()}"`;
export function isbnForms(raw) {
  const d = raw.replace(/[^0-9Xx]/g, '').toUpperCase();
  const forms = new Set([d]);
  if (d.length === 13 && d.startsWith('978')) {
    const b = d.slice(3, 12); let s = 0;
    for (let i = 0; i < 9; i++) s += (10 - i) * +b[i];
    const c = (11 - s % 11) % 11; forms.add(b + (c === 10 ? 'X' : c));
  } else if (d.length === 10) {
    const b = '978' + d.slice(0, 9); let s = 0;
    for (let i = 0; i < 12; i++) s += (i % 2 ? 3 : 1) * +b[i];
    forms.add(b + ((10 - s % 10) % 10));
  }
  return [...forms].filter(f => f.length === 10 || f.length === 13);
}
const strip = s => s.toLowerCase().normalize('NFD').replace(/\p{M}/gu, '').replace(/[^\p{L}\p{N}]+/gu, ' ').trim();
const SKIP = new Set(['le', 'la', 'les', 'l', 'un', 'une', 'des', 'de', 'du', 'd', 'the', 'a', 'an', 'et', 'tome', 't']);
const words = s => strip(s).split(' ').filter(w => w.length > 1 && !SKIP.has(w));

async function search({ query, author, isbn, language, limit }) {
  const max = Math.min(Math.max(Number(limit) || 10, 1), 20);
  const type = 'bib.doctype any "a"';
  const queryTitle = query ? strip(query) : '';
  let out = [];
  if (isbn) {
    const forms = isbnForms(isbn);
    if (forms.length) {
      const records = await sru(`(${forms.map(f => `bib.isbn all "${f}"`).join(' or ')})`, max);
      out = records.map(toRecord).filter(Boolean);
    }
  }
  const exactTitle = record => queryTitle !== '' && strip(record.title) === queryTitle;
  if (!out.length && queryTitle) {
    const tw = words(queryTitle).slice(0, 8);
    const aw = author ? words(author).slice(-2) : [];
    const filters = aw.length ? `bib.author all ${q(aw.join(' '))} and ${type}` : type;
    const candidates = Math.min(Math.max(max * 3, 15), 50);
    if (tw.length > 1) {
      // Le tri BnF par défaut peut placer toutes les éditions du titre exact après les dérivés.
      const phrase = `bib.title adj ${q(queryTitle)} and ${filters} sortBy Dat/sort.descending`;
      out = (await sru(phrase, candidates)).map(toRecord).filter(Boolean);
    }
    if (!out.some(exactTitle)) {
      const broad = `bib.title all ${q(tw.join(' ') || queryTitle)} and ${filters}`;
      const records = (await sru(broad, candidates)).map(toRecord).filter(Boolean);
      out = [...new Map([...out, ...records].map(record => [record.providerId, record])).values()];
    }
  }
  const want = language ? String(language).slice(0, 2).toLowerCase() : 'fr';
  const qw = new Set(words(queryTitle));
  const titleRank = record => exactTitle(record) ? (record.authors.length ? 2 : 1) : 0;
  const score = r => {
    let s = 0;
    if (r.languageCode === want) s += 4;
    if (r.isbn13 || r.isbn10) s += 3;
    if (r.description) s += 3;
    if (r.publishedYear) s += Math.max(0, (r.publishedYear - 1950) / 25);
    if (qw.size) { const tw = words(r.title); const inter = tw.filter(w => qw.has(w)).length; s += 4 * inter / Math.max(tw.length, qw.size); }
    return s;
  };
  out.sort((a, b) => titleRank(b) - titleRank(a) || score(b) - score(a));
  return out.slice(0, max);
}

async function lookup(id) {
  const ark = id.startsWith('ark:') ? id : `ark:/12148/${id}`;
  if (!/^ark:\/12148\/[a-z0-9]+$/i.test(ark)) return null;
  const recs = await sru(`bib.persistentid all "${ark}"`, 1);
  return recs.length ? toRecord(recs[0]) : null;
}

// ---------- HTTP ----------
const INFO = {
  name: 'BnF',
  key: 'bnf',
  version: VERSION,
  specVersion: '1',
  mediaTypes: ['book'],
  lookup: true,
  searchParams: ['isbn', 'language', 'limit'],
  supportedFields: ['title', 'subtitle', 'authors', 'description', 'publisher', 'publishedYear', 'language',
    'pageCount', 'isbn', 'genres', 'seriesName', 'seriesIndex', 'cover'],
  idMaxLength: 64,
  bookUrlTemplate: 'https://catalogue.bnf.fr/ark:/12148/{id}',
  rateLimit: { maxConcurrency: 1, minIntervalMs: MIN_INTERVAL },
  coverShape: 'portrait',
  color: '#00548c',
  avatarUrl: 'https://catalogue.bnf.fr/favicon.ico',
  ...(AUTH_TOKEN ? { authenticationRequired: true } : {}),
};

function send(res, code, body, extra = {}) {
  const s = JSON.stringify(body);
  res.writeHead(code, { 'Content-Type': 'application/json; charset=utf-8', ...extra });
  res.end(s);
}

export const server = http.createServer(async (req, res) => {
  const u = new URL(req.url, 'http://x');
  const t0 = Date.now();
  try {
    if (u.pathname === '/health') return send(res, 200, { ok: true });
    if (AUTH_TOKEN && req.headers.authorization !== `Bearer ${AUTH_TOKEN}` && req.headers.authorization !== AUTH_TOKEN)
      return send(res, 401, { error: 'unauthorized' });
    if (u.pathname === '/provider/info' || u.pathname === '/') return send(res, 200, INFO);
    if (u.pathname === '/search') {
      const p = Object.fromEntries(u.searchParams);
      if (!(p.query || '').trim() && !(p.isbn || '').trim()) return send(res, 400, { error: 'query is required' });
      if (p.mediaType && p.mediaType !== 'book') return send(res, 200, { matches: [] });
      const matches = await search(p);
      return send(res, 200, { matches });
    }
    const m = u.pathname.match(/^\/book\/(.+)$/);
    if (m) {
      const rec = await lookup(decodeURIComponent(m[1]));
      return rec ? send(res, 200, rec) : send(res, 404, { error: 'not found' });
    }
    send(res, 404, { error: 'not found' });
  } catch (e) {
    console.error(new Date().toISOString(), u.pathname.split('/')[1], e.message);
    if (e.throttled) return send(res, 429, { error: 'BnF throttled' }, { 'Retry-After': '60' });
    send(res, 502, { error: e.message });
  }
});

if (import.meta.url === `file://${process.argv[1]}`) {
  server.listen(PORT, () => console.log(`BnF provider ${VERSION} on :${PORT}`));
}
