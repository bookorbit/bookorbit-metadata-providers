import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { parseRecords, toRecord, isbnForms } from '../server.mjs';

const load = name => toRecord(parseRecords(readFileSync(new URL(`../testdata/${name}.xml`, import.meta.url), 'utf8'))[0]);

test('ISBN lookup maps the core fields', () => {
  const r = load('petit-prince-isbn');
  assert.equal(r.providerId, 'cb41023439w');
  assert.equal(r.title, 'Le petit prince');
  assert.deepEqual(r.authors, ['Antoine de Saint-Exupéry']);
  assert.equal(r.publisher, 'Gallimard');
  assert.equal(r.publishedYear, '2007');
  assert.equal(r.languageCode, 'fr');
  assert.equal(r.isbn13, '9782070612758');
  assert.ok(r.description.length > 50);
  assert.match(r.cover, /^https:\/\/catalogue\.bnf\.fr\/couverture/);
});

test('a publisher collection is not taken for a series', () => {
  assert.equal(load('petit-prince-isbn').series, undefined); // Folio junior 100
  assert.equal(load('horde-folio').series, undefined);       // Folio
});

test('a real series keeps its number', () => {
  assert.deepEqual(load('harry-potter-1').series, [{ series: 'Harry Potter', sequence: '1' }]);
  assert.deepEqual(load('trone-de-fer-integrale').series?.[0], { series: 'Le trône de fer', sequence: '3' });
});

test('ISBN-10 and ISBN-13 forms are both queried', () => {
  assert.deepEqual(isbnForms('978-2-07-061275-8').sort(), ['2070612759', '9782070612758']);
  assert.deepEqual(isbnForms('2070360024').sort(), ['2070360024', '9782070360024']);
});
