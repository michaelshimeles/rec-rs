/**
 * Passes Kick's chat on to Rec. Kick sends events only to a public web
 * address, and an app on someone's Mac has none, so Kick posts here and Rec
 * listens here.
 *
 *   POST /kick/ROOM   from Kick, signed by Kick
 *   GET  /listen      from Rec, a WebSocket, with `Authorization: Bearer SECRET`
 *
 * ROOM is the SHA-256 of SECRET, which Rec makes up. The address shown to Kick
 * therefore doesn't let anyone listen. Nothing is stored: an event goes to
 * whoever is listening at that moment, or nowhere.
 */
import { DurableObject } from 'cloudflare:workers';

export interface Env {
	ROOMS: DurableObjectNamespace<Room>;
}

const PUBLIC_KEY = 'https://api.kick.com/public/v1/public-key';
/** The largest event Rec cares about is a few kilobytes. */
const MAX_BODY = 64 * 1024;
/** An older event is a late retry or a copy of one, and of no use in a live chat. */
const MAX_AGE = 10 * 60_000;
/** One Mac listens. A few more leave room for connections that died unnoticed. */
const MAX_LISTENERS = 4;

export default {
	async fetch(request, env): Promise<Response> {
		const { pathname } = new URL(request.url);
		const room = /^\/kick\/([\w-]{43})$/.exec(pathname)?.[1];
		if (room) return request.method === 'POST' ? webhook(request, env, room) : reply(405, 'Kick posts its events here.');
		if (pathname === '/listen') return listen(request, env);
		if (pathname === '/') return reply(200, "This passes Kick's chat on to Rec, https://rec.rasmic.xyz. It stores nothing.");
		return reply(404, 'Not found.');
	}
} satisfies ExportedHandler<Env>;

const reply = (status: number, text: string) => new Response(text + '\n', { status });

async function webhook(request: Request, env: Env, room: string): Promise<Response> {
	const header = (name: string) => request.headers.get(`Kick-Event-${name}`) ?? '';
	const [id, time, signature, type] = [header('Message-Id'), header('Message-Timestamp'), header('Signature'), header('Type')];
	if (!id || !time || !signature || !type) return reply(400, 'Not an event from Kick.');
	const body = await read(request);
	if (!body) return reply(413, 'Too large.');
	if (!(await signedByKick(`${id}.${time}.`, body, signature))) return reply(401, "The signature isn't Kick's.");
	const age = Date.now() - Date.parse(time);
	// Kick only wants to hear that it arrived, also when nobody is listening: it gives up on an
	// address that keeps failing.
	if (!(age < MAX_AGE)) return reply(200, 'Too old.');
	let event: unknown;
	try {
		event = JSON.parse(new TextDecoder().decode(body));
	} catch {
		return reply(400, 'Not JSON.');
	}
	await env.ROOMS.get(env.ROOMS.idFromName(room)).send(JSON.stringify({ type, id, body: event }));
	return reply(200, 'OK');
}

/** The body, or null if it is larger than any event. */
async function read(request: Request): Promise<Uint8Array | null> {
	if (Number(request.headers.get('Content-Length') ?? 0) > MAX_BODY) return null;
	const parts: Uint8Array[] = [];
	let size = 0;
	for await (const part of request.body ?? []) {
		size += part.byteLength;
		if (size > MAX_BODY) return null;
		parts.push(part);
	}
	return join(parts, size);
}

function join(parts: Uint8Array[], size: number): Uint8Array {
	const all = new Uint8Array(size);
	let at = 0;
	for (const part of parts) {
		all.set(part, at);
		at += part.byteLength;
	}
	return all;
}

/** Kick's key, kept between requests. Kick can change it at any time. */
let key: { value: CryptoKey; at: number } | undefined;

async function kicksKey(maxAge: number): Promise<CryptoKey> {
	if (key && Date.now() - key.at < maxAge) return key.value;
	const answer = await fetch(PUBLIC_KEY);
	if (!answer.ok) throw new Error(`Kick's key: ${answer.status}`);
	const { data } = await answer.json<{ data: { public_key: string } }>();
	const der = decode(data.public_key.replace(/-----[^-]+-----|\s/g, ''));
	if (!der) throw new Error("Kick's key isn't one");
	const value = await crypto.subtle.importKey('spki', der, { name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256' }, false, ['verify']);
	key = { value, at: Date.now() };
	return value;
}

async function signedByKick(prefix: string, body: Uint8Array, signature: string): Promise<boolean> {
	const sig = decode(signature);
	if (!sig) return false;
	const start = new TextEncoder().encode(prefix);
	const signed = join([start, body], start.byteLength + body.byteLength);
	const verify = async (maxAge: number) => crypto.subtle.verify('RSASSA-PKCS1-v1_5', await kicksKey(maxAge), sig, signed);
	// With an hour-old key at most. If that says no, Kick may have a new one: look again, but not
	// for every forged request.
	return (await verify(3_600_000)) || (await verify(60_000));
}

function decode(base64: string): Uint8Array | null {
	try {
		return Uint8Array.from(atob(base64), (c) => c.charCodeAt(0));
	} catch {
		return null;
	}
}

async function listen(request: Request, env: Env): Promise<Response> {
	if (request.headers.get('Upgrade')?.toLowerCase() !== 'websocket') return reply(426, 'Rec listens here with a WebSocket.');
	const secret = /^Bearer ([\w-]{43})$/.exec(request.headers.get('Authorization') ?? '')?.[1];
	if (!secret) return reply(401, 'No secret.');
	const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(secret)));
	const room = btoa(String.fromCharCode(...hash)).replaceAll('+', '-').replaceAll('/', '_').replace('=', '');
	return env.ROOMS.get(env.ROOMS.idFromName(room)).fetch(request);
}

/** The listeners of one address. It sleeps between events, with the connections open. */
export class Room extends DurableObject<Env> {
	constructor(ctx: DurableObjectState, env: Env) {
		super(ctx, env);
		// Rec asks now and then if the connection still works. This answers without waking the room.
		ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair('ping', 'pong'));
	}

	async fetch(): Promise<Response> {
		const [client, server] = Object.values(new WebSocketPair());
		// Numbered as they come: Cloudflare lists them in no order it promises.
		const number = (socket: WebSocket): number => socket.deserializeAttachment() ?? 0;
		const open = this.ctx.getWebSockets().sort((a, b) => number(a) - number(b));
		if (open.length >= MAX_LISTENERS) open[0].close(4000, 'Too many listeners');
		this.ctx.acceptWebSocket(server);
		server.serializeAttachment(open.length ? number(open[open.length - 1]) + 1 : 1);
		return new Response(null, { status: 101, webSocket: client });
	}

	/** Send `text` to everyone listening. */
	send(text: string): void {
		for (const socket of this.ctx.getWebSockets()) {
			try {
				socket.send(text);
			} catch {
				// It is closing.
			}
		}
	}

	webSocketMessage(): void {}
}
