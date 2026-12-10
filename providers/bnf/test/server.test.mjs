import assert from 'node:assert/strict';
import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { after, before, test } from 'node:test';

process.env.MIN_INTERVAL_MS = '1';
const { server } = await import('../server.mjs');
const request = globalThis.fetch;
const fixture = name => readFileSync(new URL(`../testdata/${name}.xml`, import.meta.url), 'utf8');
const recordedBook = fixture('petit-prince-isbn');
const record = xml => xml.match(/<mxc:record\b[\s\S]*?<\/mxc:record>/)[0];
const response = (...records) => `<srw:searchRetrieveResponse xmlns:srw="http://www.loc.gov/zing/srw/">
  <srw:numberOfRecords>${records.length}</srw:numberOfRecords><srw:records>${records.join('')}</srw:records>
</srw:searchRetrieveResponse>`;

before(async () => {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
});
after(() => server.close());

const get = path => request(`http://127.0.0.1:${server.address().port}${path}`);
const stubSru = (t, answer) => t.mock.method(globalThis, 'fetch', async input => {
  const url = new URL(input);
  assert.equal(url.origin + url.pathname, 'https://catalogue.bnf.fr/api/SRU');
  return new Response(answer(url.searchParams.get('query')));
});

test('SRU diagnostics fail search and lookup, and explicit zero records return 404 for lookup', async t => {
  stubSru(t, query => query.includes('cb00000000z') ? response() : fixture('sru-diagnostic'));
  assert.equal((await get('/search?query=Le+Petit+Prince')).status, 502);
  assert.equal((await get('/book/cb41023439w')).status, 502);
  assert.equal((await get('/book/cb00000000z')).status, 404);
});

test('ISBN search and lookup skip a card game', async t => {
  stubSru(t, () => fixture('petit-prince-card-game'));
  const search = await get('/search?isbn=9782215127390&mediaType=book');
  assert.equal(search.status, 200);
  assert.deepEqual(await search.json(), { matches: [] });
  assert.equal((await get('/book/cb443867686')).status, 404);
});

test('book search tries a phrase and ranks an exact title first', async t => {
  const edition = record(recordedBook);
  const related = edition.replaceAll('cb41023439w', 'cb00000000x')
    .replace('Le petit prince</mxc:subfield>', 'Le petit prince et Okoda</mxc:subfield>');
  assert.notEqual(edition, related);
  const upstream = stubSru(t, query => {
    assert.equal(query, 'bib.title adj "le petit prince" and bib.doctype any "a" sortBy Dat/sort.descending');
    return response(related, edition);
  });
  const search = await get('/search?query=Le+Petit+Prince&limit=1');
  assert.equal(search.status, 200);
  assert.deepEqual((await search.json()).matches.map(book => book.providerId), ['cb41023439w']);
  assert.equal(upstream.mock.callCount(), 1);
});

test('single-letter title searches reach BnF', async t => {
  const upstream = stubSru(t, query => {
    assert.equal(query, 'bib.title all "v" and bib.author all "thomas pynchon" and bib.doctype any "a"');
    return fixture('pynchon-v');
  });
  const search = await get('/search?query=V.&author=Thomas+Pynchon');
  assert.equal(search.status, 200);
  assert.match((await search.json()).matches[0].title, /^V\.?$/);
  assert.equal(upstream.mock.callCount(), 1);
});
