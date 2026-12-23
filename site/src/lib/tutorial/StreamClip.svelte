<script lang="ts">
	import Fit from '#lib/cards/Fit.svelte';
	import { clock } from '#lib/demo/script.js';
	import { along, easeInOut, envelope, span, type Keyframe } from '#lib/ease.js';
	import Cursor from '#lib/rec/Cursor.svelte';

	/** Plays the Stream section of Rec's sidebar for `step`. Its first clip is a key on a platform's website. */
	let { step, t, still }: { step: number; t: number; still: boolean } = $props();

	const REST = { x: 402, y: 330 };
	/** The middle of each control, with YouTube and Twitch both on. */
	const COPY = { x: 344, y: 110 };
	const TWITCH = { x: 339, y: 162 };
	const FIELDS = [
		{ x: 190, y: 123 },
		{ x: 190, y: 224 }
	];
	const SAVES = [
		{ x: 328, y: 123 },
		{ x: 328, y: 224 }
	];
	const GO = { x: 250, y: 277 };
	/** The last two clips scroll the sidebar to its end, where Go Live stays put as the rows above it change. */
	const END = 364;

	const COPIED = 1300;
	const TWITCH_ON = 1300;
	const PASTE = [900, 3000];
	const SAVE = [1900, 4000];
	const PRESS = 1300;
	const CONNECTED = [2300, 2700];
	const STOP = 5200;

	/** Moves to each point and holds there while it clicks. */
	const path = (...stops: ({ t: number } & { x: number; y: number })[]): Keyframe[] => [
		{ t: 0, ...REST },
		...stops.flatMap(({ t, x, y }) => [
			{ t: t - 150, x, y },
			{ t: t + 250, x, y }
		])
	];

	const CLIPS = [
		{ length: 4200, still: 2400, clicks: [COPIED], cursor: path({ t: COPIED, ...COPY }, { t: 3000, ...REST }) },
		{ length: 4200, still: 2600, clicks: [TWITCH_ON], cursor: path({ t: TWITCH_ON, ...TWITCH }, { t: 3000, ...REST }) },
		{
			length: 6400,
			still: 3300,
			clicks: [...PASTE, ...SAVE],
			cursor: path(
				{ t: PASTE[0], ...FIELDS[0] },
				{ t: SAVE[0], ...SAVES[0] },
				{ t: PASTE[1], ...FIELDS[1] },
				{ t: SAVE[1], ...SAVES[1] },
				{ t: 5400, ...REST }
			)
		},
		{ length: 6000, still: 4500, clicks: [PRESS], cursor: path({ t: PRESS, ...GO }, { t: 3400, ...REST }) },
		{ length: 7000, still: 2500, clicks: [STOP], cursor: path({ t: 3600, ...REST }, { t: STOP, ...GO }) }
	];

	let clip = $derived(CLIPS[step]);
	let ms = $derived(still ? clip.still : t % clip.length);
	let cursor = $derived(along(clip.cursor, ms));
	const down = (at: number) => ms >= at - 60 && ms < at + 130;
	let clicking = $derived(clip.clicks.some(down));

	let copied = $derived(ms >= COPIED && ms < COPIED + 2000);
	let twitch = $derived(step === 1 ? easeInOut(span(ms, TWITCH_ON, TWITCH_ON + 260)) : 1);
	let live = $derived((step === 3 && ms >= PRESS) || (step === 4 && ms < STOP));
	let ready = $derived(step > 2 || (step === 2 && ms >= SAVE[1]));
	let button = $derived(live ? 'Stop Streaming' : twitch > 0.5 ? 'Go Live on 2 Destinations' : 'Go Live');

	/** What the row under a platform's switch says. */
	function row(i: number) {
		if (live) {
			// The last clip picks up a stream that has been running for a while.
			const since = step === 4 ? ms + 754_000 : ms - CONNECTED[i];
			if (since < 0) return { kind: 'starting' as const };
			const rate = ([9.2, 6.2][i] + 0.12 * Math.sin(Math.floor(ms / 500) * 2.1 + i)).toFixed(1);
			return { kind: 'live' as const, text: `${clock(since)}  ${rate} Mb/s` };
		}
		if (step > 2 || (step === 2 && ms >= SAVE[i])) return { kind: 'saved' as const };
		return { kind: 'key' as const, filled: step === 2 && ms >= PASTE[i] + 200 };
	}
	let rows = $derived([row(0), row(1)]);
	const QUALITY = ['YouTube: up to 1080p HEVC 9 Mb/s.', 'Twitch: up to 1080p H.264 6 Mb/s.', 'Your upload needs about 19 Mb/s.'];
	let quality = $derived(twitch > 0.5 ? QUALITY.join(' ') : 'Up to 1080p HEVC 9 Mb/s. Your upload needs about 12 Mb/s.');
	let shown = $derived(still ? 1 : envelope(ms, 0, 180, clip.length - 180, clip.length));
</script>

{#snippet switcher(on: number)}
	<span class={['switch', { on: on > 0.5, locked: live }]}><i style:left="{2 + 12 * on}px"></i></span>
{/snippet}

{#snippet status(i: number)}
	{@const r = rows[i]}
	{#if !live}
		<div class="line">
			<span class="small">Sign in to skip the key</span>
			<span class="push button">Set Up…</span>
		</div>
	{/if}
	<div class="line">
		{#if r.kind === 'live'}
			<span class="dot">●</span><span class="small live">{r.text}</span>
		{:else if r.kind === 'starting'}
			<span class="small">starting…</span>
		{:else if r.kind === 'saved'}
			<span class="small">Stream key in Keychain</span>
			<span class="push button">Remove</span>
		{:else}
			<span class={['field', { focus: step === 2 && ms >= PASTE[i] && ms < SAVE[i] }]}>
				{#if r.filled}••••••••••••••••••••{:else}<span class="placeholder">Stream key</span>{/if}
			</span>
			<span class={['button save', { off: !r.filled, pressed: down(SAVE[i]) }]}>Save</span>
		{/if}
	</div>
{/snippet}

<!-- The same shape as RecordClip's view. -->
<Fit width={460} height={372}>
	<div class="wallpaper"></div>
	<div class="clip" style:opacity={0.35 + 0.65 * shown}>
		{#if step === 0}
			<div class="site app">
				<b>Stream key</b>
				<div class="line">
					<span class="field">••••-••••-••••-••••-••••</span>
					<span class={['button copy', { pressed: down(COPIED) }]}>{copied ? 'Copied' : 'Copy'}</span>
				</div>
				<i class="divider"></i>
				<dl>
					<dt>YouTube</dt>
					<dd>Create › Go live › Stream</dd>
					<dt>Twitch</dt>
					<dd>Settings › Stream</dd>
					<dt>Kick</dt>
					<dd>Channel › Stream URL &amp; Key</dd>
					<dt>X</dt>
					<dd>Live Studio › your source</dd>
				</dl>
			</div>
		{:else}
			<div class={['sidebar app', { end: step > 2 }]} style:bottom={step > 2 ? `${372 - END}px` : null}>
				<div class="header">
					<svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true">
						<path d="M7 6.2v.1M4.8 4.2a3 3 0 0 0 0 4.2M9.2 4.2a3 3 0 0 1 0 4.2M3.1 2.6a5.3 5.3 0 0 0 0 7.6M10.9 2.6a5.3 5.3 0 0 1 0 7.6" />
					</svg>
					STREAM
				</div>
				<div class="group">
					<div class="row"><span>YouTube</span>{@render switcher(1)}</div>
					{@render status(0)}
					<i class="divider"></i>
					<div class="row"><span>Twitch</span>{@render switcher(twitch)}</div>
					<div class="grow" style:height="{(live ? 30 : 60) * twitch}px" style:opacity={twitch}>{@render status(1)}</div>
					<i class="divider"></i>
					<div class="row"><span>Kick</span>{@render switcher(0)}</div>
					<i class="divider"></i>
					<div class="row"><span>X</span>{@render switcher(0)}</div>
					<i class="divider"></i>
					<span class={['button add', { off: live }]}>+ Add Server</span>
					<i class="divider"></i>
					<div class="row"><span>Record when I go live</span><span class={['switch', { locked: live }]}><i style:left="2px"></i></span></div>
					<i class="divider"></i>
					<span class={['go', { ready, live, pressed: (step === 3 && down(PRESS)) || (step === 4 && down(STOP)) }]}>
						{button}
					</span>
					<span class="small quality">{quality}</span>
				</div>
			</div>
		{/if}
	</div>
	{#if !still}<Cursor x={cursor.x} y={cursor.y} pressed={clicking} />{/if}
</Fit>

<style>
	.wallpaper,
	.clip {
		position: absolute;
		inset: 0;
	}

	.wallpaper {
		background-color: #0c0b14;
		background-image:
			radial-gradient(circle farthest-corner at 22% 18%, rgba(98, 84, 220, 0.4), transparent 58%),
			radial-gradient(circle farthest-corner at 96% 100%, rgba(40, 150, 190, 0.3), transparent 60%),
			linear-gradient(160deg, #15132a, #0b0a14 55%, #0d1220);
	}

	.sidebar,
	.site {
		position: absolute;
		left: 78px;
		width: 304px;
		border-radius: 12px;
		background: var(--sidebar);
		box-shadow:
			0 0 0 0.5px rgba(255, 255, 255, 0.16),
			0 24px 50px -12px rgba(0, 0, 0, 0.6);
		color: var(--text);
		font: 13px/16px var(--sans);
	}

	/* The view shows the sidebar's top or, once it has scrolled, its end. */
	.sidebar {
		top: 7px;
		padding: 10px 16px 16px;
	}

	.sidebar.end {
		top: auto;
	}

	.site {
		top: 54px;
		padding: 20px;
	}

	.site b {
		display: block;
		margin-bottom: 10px;
		font-weight: 600;
	}

	.site .divider {
		margin: 18px 0 14px;
	}

	dl {
		display: grid;
		grid-template-columns: 64px 1fr;
		gap: 8px 0;
		margin: 0;
		font-size: 12px;
	}

	dt {
		color: var(--secondary);
	}

	dd {
		margin: 0;
	}

	.header {
		display: flex;
		align-items: center;
		gap: 6px;
		margin-bottom: 8px;
		padding-left: 2px;
		color: var(--secondary);
		font-size: 10.5px;
		font-weight: 600;
		letter-spacing: 0.06em;
		line-height: 14px;
	}

	svg {
		flex-shrink: 0;
		fill: none;
		stroke: currentColor;
		stroke-width: 1.3;
		stroke-linecap: round;
		stroke-linejoin: round;
	}

	.group {
		display: flex;
		flex-direction: column;
		align-items: stretch;
		gap: 6px;
		padding: 8px 12px;
		border-radius: 10px;
		background: var(--group);
		box-shadow: inset 0 0 0 1px var(--group-edge);
	}

	.row,
	.line {
		display: flex;
		align-items: center;
	}

	.row {
		justify-content: space-between;
		height: 28px;
	}

	.line {
		gap: 6px;
		height: 24px;
	}

	/* 24 px of line and the group's 6 px gap, so the rows below close up when it shrinks. */
	.grow {
		display: flex;
		flex-direction: column;
		flex-shrink: 0;
		gap: 6px;
		margin-bottom: -6px;
		overflow: hidden;
	}

	/* Room for three lines, so the button above holds still in every font. */
	.quality {
		height: 42px;
	}

	.divider {
		display: block;
		flex-shrink: 0;
		height: 1px;
		background: color-mix(in srgb, var(--separator) 70%, transparent);
	}

	.switch {
		position: relative;
		width: 30px;
		height: 18px;
		border-radius: 9px;
		background: var(--switch-off);
		transition: background-color 0.2s;
	}

	.switch.on {
		background: var(--accent);
	}

	.switch.locked {
		opacity: 0.45;
	}

	.switch i {
		position: absolute;
		top: 2px;
		width: 14px;
		height: 14px;
		border-radius: 50%;
		background: #fff;
		box-shadow: 0 0.5px 1px rgba(0, 0, 0, 0.3);
	}

	.field {
		flex: 1;
		min-width: 0;
		height: 24px;
		padding: 0 8px;
		overflow: hidden;
		border-radius: 6px;
		background: var(--control);
		box-shadow: inset 0 0 0 1px var(--control-edge);
		font-size: 12px;
		line-height: 24px;
		white-space: nowrap;
	}

	.field.focus {
		box-shadow: inset 0 0 0 1.5px var(--accent);
	}

	.placeholder {
		color: var(--secondary);
	}

	.button {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		height: 22px;
		padding: 0 9px;
		border-radius: 6px;
		background: var(--control);
		box-shadow: inset 0 0 0 1px var(--control-edge);
		white-space: nowrap;
		transition: filter 0.1s;
	}

	.push {
		margin-left: auto;
	}

	.save {
		width: 52px;
		height: 24px;
	}

	.copy {
		width: 64px;
		height: 24px;
	}

	.add {
		align-self: flex-start;
	}

	.off {
		opacity: 0.45;
	}

	.pressed {
		filter: brightness(1.35);
	}

	:global(:root[data-theme='light']) .pressed {
		filter: brightness(0.85);
	}

	.small {
		color: var(--secondary);
		font-size: 11px;
		line-height: 14px;
	}

	.small.live {
		color: var(--text);
		font-variant-numeric: tabular-nums;
		white-space: pre;
	}

	.dot {
		color: var(--rec);
		font-size: 11px;
	}

	.go {
		display: grid;
		place-items: center;
		height: 28px;
		border-radius: 7px;
		background: var(--control);
		color: var(--secondary);
		font-weight: 600;
		transition:
			background-color 0.2s,
			filter 0.1s;
	}

	.go.ready {
		background: var(--accent);
		color: #fff;
	}

	.go.live {
		background: var(--rec);
		color: #fff;
	}
</style>
