// The relay in Cloudflare's own runtime, with a stand-in for Kick's key.
import assert from 'node:assert/strict';
import { createHash, generateKeyPairSync, randomBytes, sign } from 'node:crypto';
import { after, before, test } from 'node:test';
import { build } from 'esbuild';
import { Miniflare, Response } from 'miniflare';

const keys = () => generateKeyPairSync('rsa', { modulusLength: 2048 });
const kick = keys();
let asked = 0;
let mf;

before(async () => {
	const out = await build({ entryPoints: ['src/index.ts'], bundle: true, format: 'esm', target: 'es2022', external: ['cloudflare:workers'], write: false });
	mf = new Miniflare({
		modules: [{ type: 'ESModule', path: 'index.js', contents: out.outputFiles[0].text }],
		compatibilityDate: '2026-01-01',
		durableObjects: { ROOMS: { className: 'Room', useSQLite: true } },
		outboundService(request) {
			assert.equal(request.url, 'https://api.kick.com/public/v1/public-key');
			asked++;
			return Response.json({ data: { public_key: kick.publicKey.export({ type: 'spki', format: 'pem' }) }, message: 'OK' });
		}
	});
	await mf.ready;
});
after(() => mf?.dispose());

const secret = () => randomBytes(32).toString('base64url');
const room = (s) => createHash('sha256').update(s).digest('base64url');

function post(where, event, { id = randomBytes(8).toString('hex'), time = new Date().toISOString(), type = 'chat.message.sent', by = kick, body = JSON.stringify(event), sent = body } = {}) {
	return mf.dispatchFetch(`http://relay/kick/${where}`, {
		method: 'POST',
		body: sent,
		headers: {
			'Kick-Event-Message-Id': id,
			'Kick-Event-Message-Timestamp': time,
			'Kick-Event-Type': type,
			'Kick-Event-Version': '1',
			'Kick-Event-Signature': sign('sha256', Buffer.from(`${id}.${time}.${body}`), by.privateKey).toString('base64')
		}
	});
}

async function listener(s) {
	const answer = await mf.dispatchFetch('http://relay/listen', { headers: { Upgrade: 'websocket', Authorization: `Bearer ${s}` } });
	assert.equal(answer.status, 101);
	const heard = [];
	answer.webSocket.accept();
	answer.webSocket.addEventListener('message', (m) => heard.push(m.data));
	return { socket: answer.webSocket, heard };
}

async function until(cond) {
	for (let i = 0; i < 100 && !cond(); i++) await new Promise((r) => setTimeout(r, 20));
	assert.ok(cond());
}
const settle = () => new Promise((r) => setTimeout(r, 150));

test("an event reaches its room's listener as Kick sent it, and nobody else's", async () => {
	const [mine, other] = [secret(), secret()];
	const [a, b] = [await listener(mine), await listener(other)];
	const event = { message_id: 'm1', content: 'こんにちは 🎉 "quoted"', broadcaster: { user_id: 1 } };
	assert.equal((await post(room(mine), event, { id: 'E1' })).status, 200);
	await until(() => a.heard.length === 1);
	assert.deepEqual(JSON.parse(a.heard[0]), { type: 'chat.message.sent', id: 'E1', body: event });
	await settle();
	assert.equal(b.heard.length, 0);
});

test('only what Kick signed goes through', async () => {
	const s = secret();
	const { heard } = await listener(s);
	assert.equal((await post(room(s), { a: 1 }, { by: keys() })).status, 401, 'another key');
	assert.equal((await post(room(s), { a: 1 }, { sent: '{"a":2}' })).status, 401, 'a changed body');
	const bare = await mf.dispatchFetch(`http://relay/kick/${room(s)}`, { method: 'POST', body: '{}' });
	assert.equal(bare.status, 400, 'no signature');
	const old = new Date(Date.now() - 3_600_000).toISOString();
	assert.equal((await post(room(s), { a: 1 }, { time: old })).status, 200, 'an old event is taken');
	assert.equal((await post(room(s), { a: 1 }, { time: 'never' })).status, 200);
	await settle();
	assert.equal(heard.length, 0, 'and dropped');
});

test('forged events do not make it ask Kick for the key every time', async () => {
	const before = asked;
	for (let i = 0; i < 5; i++) assert.equal((await post(room(secret()), {}, { by: keys() })).status, 401);
	assert.ok(asked - before <= 1, `${asked - before} times`);
});

test('the address shown to Kick opens nothing', async () => {
	const s = secret();
	const { heard } = await listener(s);
	const snoop = await listener(room(s));
	await post(room(s), { a: 1 });
	await until(() => heard.length === 1);
	await settle();
	assert.equal(snoop.heard.length, 0);
	for (const Authorization of ['', 'Bearer short', `Basic ${s}`]) {
		const r = await mf.dispatchFetch('http://relay/listen', { headers: { Upgrade: 'websocket', Authorization } });
		assert.equal(r.status, 401);
	}
});

test('Kick gets a yes when nobody is listening', async () => {
	assert.equal((await post(room(secret()), { a: 1 })).status, 200);
});

test('it answers pings, and an old listener makes room for a new one', async () => {
	const s = secret();
	const first = await listener(s);
	let closed = 0;
	first.socket.addEventListener('close', (e) => (closed = e.code));
	first.socket.send('ping');
	await until(() => first.heard.includes('pong'));
	const more = [];
	for (let i = 0; i < 4; i++) more.push(await listener(s));
	await until(() => closed === 4000);
	await post(room(s), { a: 1 });
	await until(() => more.every((l) => l.heard.length === 1));
});

test('large bodies and odd paths', async () => {
	assert.equal((await post(room(secret()), { a: 'x'.repeat(70_000) })).status, 413);
	assert.equal((await mf.dispatchFetch('http://relay/kick/short', { method: 'POST' })).status, 404);
	assert.equal((await mf.dispatchFetch(`http://relay/kick/${room(secret())}`)).status, 405);
	assert.equal((await mf.dispatchFetch('http://relay/listen')).status, 426);
	assert.equal((await mf.dispatchFetch('http://relay/')).status, 200);
});
