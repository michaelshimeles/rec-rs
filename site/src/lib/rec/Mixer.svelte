<script lang="ts" module>
	export type Channel = { name: string; level: number; peak: number; gain: number };

	/** Where a level in dB sits on a fader, from 0 to 1 (FADER_SCALE in src/app/widgets.rs). */
	const SCALE = [
		[-60, 0],
		[-40, 0.12],
		[-30, 0.25],
		[-20, 0.4],
		[-10, 0.55],
		[0, 0.7],
		[6, 0.8],
		[12, 0.88],
		[24, 1]
	];

	export function faderPos(db: number) {
		const i = Math.max(1, SCALE.findIndex(([d]) => db <= d));
		const [[d0, p0], [d1, p1]] = [SCALE[i - 1], SCALE[i]];
		return p0 + ((db - d0) / (d1 - d0)) * (p1 - p0);
	}

	/** The fader's length in points, and how far in from its ends the knob stops. */
	export const FADER = { w: 334, inset: 7.5 };
</script>

<script lang="ts">
	import { clamp } from '#lib/ease.js';

	/** Rec's audio mixer: for each source a mute button, a level meter over its fader, and the fader's level. */
	let { channels }: { channels: Channel[] } = $props();

	const frac = (x: number) => clamp((x + 60) / 60);
	const ZONES = [
		{ from: -60, to: -18, color: '#34c759' },
		{ from: -18, to: -6, color: '#fc0' },
		{ from: -6, to: 0, color: 'var(--rec)' }
	];
	const knob = (gain: number) => FADER.inset + faderPos(gain) * (FADER.w - 2 * FADER.inset);
	const text = (gain: number) => (Math.abs(gain) < 0.05 ? '0.0 dB' : `${gain > 0 ? '+' : '-'}${Math.abs(gain).toFixed(1)} dB`);
</script>

<div class="mixer">
	{#each channels as c (c.name)}
		<div class="channel">
			<span class="name">{c.name}</span>
			<svg width="22" height="22" viewBox="0 0 22 22" aria-hidden="true">
				<path d="M4.5 9h3L11 5.5v11L7.5 13h-3z" class="speaker" />
				<path d="M13.6 8.6a3.5 3.5 0 0 1 0 4.8M15.8 6.6a6.5 6.5 0 0 1 0 8.8" />
			</svg>
			<div class="levels" style:width="{FADER.w}px">
				<span class="meter">
					{#each ZONES as z (z.from)}
						{#if c.level > z.from}
							<i
								style:left="{frac(z.from) * 100}%"
								style:width="{(frac(Math.min(c.level, z.to)) - frac(z.from)) * 100}%"
								style:background={z.color}
							></i>
						{/if}
					{/each}
					{#if c.peak > -60}<b style:left="{frac(c.peak) * 100}%"></b>{/if}
				</span>
				<span class="fader">
					<i class="track"></i>
					<i class="fill" style:width="{knob(c.gain)}px"></i>
					<i class="unity" style:left="{knob(0)}px"></i>
					<i class="knob" style:left="{knob(c.gain)}px"></i>
				</span>
			</div>
			<span class="value">{text(c.gain)}</span>
		</div>
	{/each}
</div>

<style>
	.mixer {
		display: flex;
		flex-direction: column;
		gap: 4px;
		color: var(--secondary);
		font-size: 11px;
		line-height: 14px;
	}

	.channel {
		display: flex;
		align-items: center;
		gap: 6px;
		height: 22px;
	}

	.name {
		width: 44px;
	}

	svg {
		fill: none;
		stroke: currentColor;
		stroke-width: 1.4;
		stroke-linecap: round;
	}

	.speaker {
		fill: currentColor;
		stroke: none;
	}

	.levels {
		display: flex;
		flex-direction: column;
		gap: 1px;
	}

	.meter {
		position: relative;
		height: 6px;
		overflow: hidden;
		border-radius: 2px;
		background: var(--control);
	}

	:global(:root[data-theme='light']) .meter {
		background: #e3e3e6;
	}

	.meter i,
	.meter b {
		position: absolute;
		top: 0;
		bottom: 0;
	}

	.meter i {
		border-radius: 2px;
	}

	.meter b {
		width: 2px;
		margin-left: -1px;
		background: var(--text);
	}

	.fader {
		position: relative;
		height: 15px;
	}

	.fader i {
		position: absolute;
		top: 5.5px;
		left: 0;
		height: 4px;
		border-radius: 2px;
	}

	.track {
		right: 0;
		background: var(--track);
	}

	.fill {
		background: var(--accent);
	}

	.fader .unity {
		top: 1px;
		width: 1px;
		height: 13px;
		border-radius: 0;
		background: var(--tertiary);
	}

	.fader .knob {
		top: 1px;
		width: 13px;
		height: 13px;
		margin-left: -6.5px;
		border-radius: 50%;
		background: #fff;
		box-shadow:
			0 0 0 0.5px rgba(0, 0, 0, 0.12),
			0 1px 2px rgba(0, 0, 0, 0.35);
	}

	.value {
		width: 62px;
		height: 20px;
		border-radius: 5px;
		background: var(--control);
		box-shadow: inset 0 0 0 1px var(--control-edge);
		color: var(--text);
		line-height: 20px;
		text-align: center;
		font-variant-numeric: tabular-nums;
	}
</style>
