<script lang="ts">
	import type { Component } from 'svelte';
	import type { Attachment } from 'svelte/attachments';
	import { reducedMotion, reveal, whileVisible } from '#lib/motion.svelte.js';
	import type { Step } from './guides.js';

	/** Numbered steps beside a clip that shows the one the visitor picks. */
	let {
		title,
		steps,
		Clip
	}: { title: string; steps: Step[]; Clip: Component<{ step: number; t: number; still: boolean }> } = $props();

	let step = $state(0);
	let t = $state(0);

	function show(i: number) {
		step = i;
		t = 0;
	}

	const observe: Attachment<HTMLElement> = (node) => {
		if (reducedMotion.current) return;
		return whileVisible(node, (dt) => (t += dt));
	};
</script>

<div class="guide">
	<h3 {@attach reveal}>{title}</h3>
	<div class="columns">
		<ol {@attach reveal}>
			{#each steps as s, i (s.title)}
				<li class={{ active: i === step }}>
					<span class="num" aria-hidden="true">{i + 1}</span>
					<div>
						<button type="button" aria-current={i === step ? 'step' : undefined} onclick={() => show(i)}>{s.title}</button>
						<p>
							{#each s.body as part, j (j)}{#if typeof part === 'string'}{part}{:else}<a href={part.href}>{part.text}</a>{/if}{/each}
						</p>
					</div>
				</li>
			{/each}
		</ol>
		<div class="clip" role="img" aria-label={steps[step].alt} {@attach observe}>
			<Clip {step} {t} still={reducedMotion.current} />
		</div>
	</div>
</div>

<style>
	h3 {
		margin: 0 0 14px;
		font: 600 16px/20px var(--sans);
		letter-spacing: -0.01em;
	}

	.columns {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(0, 1.1fr);
		align-items: start;
		gap: 32px;
	}

	ol {
		display: flex;
		flex-direction: column;
		gap: 2px;
		margin: 0;
		padding: 0;
		list-style: none;
	}

	li {
		position: relative;
		display: flex;
		gap: 14px;
		padding: 12px 16px 14px 14px;
		border-radius: 14px;
		transition: background-color 0.2s;
	}

	li:hover {
		background: color-mix(in srgb, var(--fg) 4%, transparent);
	}

	li.active {
		background: var(--card);
		box-shadow: var(--card-edge);
	}

	.num {
		display: grid;
		flex-shrink: 0;
		place-items: center;
		width: 24px;
		height: 24px;
		border-radius: 50%;
		background: color-mix(in srgb, var(--fg) 7%, transparent);
		font: 11px/14px var(--mono);
		transition:
			background-color 0.2s,
			color 0.2s;
	}

	.active .num {
		background: var(--solid);
		color: var(--on-solid);
	}

	button {
		padding: 0;
		border: 0;
		background: none;
		color: var(--fg);
		font: 600 15px/24px var(--sans);
		letter-spacing: -0.01em;
		text-align: left;
		cursor: pointer;
	}

	/* The whole step takes the click, and its links sit above that. */
	button::after {
		position: absolute;
		inset: 0;
		border-radius: 14px;
		content: '';
	}

	button:focus-visible {
		outline: none;
	}

	button:focus-visible::after {
		outline: 2px solid var(--blue);
		outline-offset: -2px;
	}

	p {
		margin: 2px 0 0;
		color: var(--muted);
		font-size: 14px;
		line-height: 21px;
		text-wrap: pretty;
	}

	a {
		position: relative;
		z-index: 1;
		text-underline-offset: 2px;
	}

	a:hover {
		color: var(--fg);
	}

	.clip {
		position: sticky;
		top: 88px;
		z-index: 2;
		overflow: hidden;
		border-radius: 16px;
		background: #0c0b14;
		box-shadow: var(--card-edge);
	}

	@media (max-width: 860px) {
		.columns {
			grid-template-columns: minmax(0, 1fr);
			gap: 14px;
		}

		.clip {
			top: 72px;
			order: -1;
			width: 100%;
			max-width: 520px;
			box-shadow:
				var(--card-edge),
				0 0 0 8px var(--bg);
		}
	}

	/* On a short screen a pinned clip would cover the steps. */
	@media (max-width: 860px) and (max-height: 640px) {
		.clip {
			position: static;
		}
	}
</style>
