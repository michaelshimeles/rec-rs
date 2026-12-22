<script lang="ts" module>
	/** Every clip is laid out in this shape. */
	export const VIEW = { w: 420, h: 340 };
</script>

<script lang="ts">
	import Fit from '#lib/cards/Fit.svelte';
	import Scene from '#lib/demo/Scene.svelte';
	import { along, clamp, easeInOut, lerp, span } from '#lib/ease.js';
	import { FADER, faderPos } from '#lib/rec/Mixer.svelte';

	/** Plays the part of the page's demo that shows `step`, zoomed in on the controls it uses. */
	let { step, t, still }: { step: number; t: number; still: boolean } = $props();

	/** From `from` to `to` on the demo's timeline, seen from each shot's corner and width in turn. */
	type Clip = { from: number; to: number; still: number; shots: { t: number; x: number; y: number; w: number }[] };

	const CLIPS: Clip[] = [
		{ from: 900, to: 4500, still: 2350, shots: [{ t: 0, x: 490, y: 56, w: 620 }] },
		{
			from: 4900,
			to: 9700,
			still: 9400,
			shots: [
				{ t: 0, x: 560, y: 56, w: 550 },
				{ t: 7450, x: 100, y: 90, w: 690 }
			]
		},
		// The demo holds still here while the mic's fader moves.
		{ from: 9500, to: 9500, still: 9500, shots: [{ t: 0, x: 300, y: 265, w: 540 }] },
		{
			from: 9700,
			to: 14_200,
			still: 10_700,
			shots: [
				{ t: 0, x: 95, y: 40, w: 850 },
				{ t: 11_700, x: 95, y: 330, w: 480 }
			]
		},
		{ from: 18_900, to: 23_400, still: 22_600, shots: [{ t: 0, x: 155, y: 16, w: 890 }] }
	];

	const SOUND = 2;
	const MIX = { length: 5200, grab: 1300, drop: 2500, gain: 6 };
	/** The mic fader's left end on the demo's stage, and the middle of its knob. */
	const MIC = { x: 410, y: 673 };
	const knobX = (gain: number) => MIC.x + FADER.inset + faderPos(gain) * (FADER.w - 2 * FADER.inset);

	let clip = $derived(CLIPS[step]);
	let at = $derived(still ? clip.still : clip.from + (t % Math.max(1, clip.to - clip.from)));
	let shot = $derived(clip.shots.findLast((s) => at >= s.t) ?? clip.shots[0]);
	let zoom = $derived(VIEW.w / shot.w);

	let mic = $derived.by(() => {
		if (step !== SOUND) return undefined;
		const ms = still ? MIX.drop : t % MIX.length;
		// The fader is linear between 0 and +6 dB, so the knob and the pointer stay together.
		const gain = clamp(lerp(0, MIX.gain, easeInOut(span(ms, MIX.grab, MIX.drop))), 0, MIX.gain);
		const pointer = along(
			[
				{ t: 0, x: 640, y: 560 },
				{ t: 300, x: 640, y: 560 },
				{ t: MIX.grab - 200, x: knobX(0), y: MIC.y },
				{ t: MIX.grab, x: knobX(0), y: MIC.y },
				{ t: MIX.drop, x: knobX(MIX.gain), y: MIC.y },
				{ t: MIX.drop + 500, x: knobX(MIX.gain), y: MIC.y },
				{ t: MIX.drop + 1400, x: 700, y: 580 }
			],
			ms
		);
		return { t: ms, gain, cursor: pointer };
	});
</script>

<Fit width={VIEW.w} height={VIEW.h}>
	<div class="camera" style:transform="scale({zoom}) translate({-shot.x}px, {-shot.y}px)">
		<Scene t={at} captions={false} {mic} />
	</div>
</Fit>

<style>
	.camera {
		transform-origin: 0 0;
		transition: transform 0.7s cubic-bezier(0.3, 0.7, 0.2, 1);
	}
</style>
