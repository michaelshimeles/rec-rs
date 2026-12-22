/** Text with links in it. */
export type Body = (string | { text: string; href: string })[];

/** `alt` describes the step's clip to screen readers. */
export type Step = { title: string; body: Body; alt: string };

// The steps follow the version people can download, so check them against the app with each release.
export const RECORD: Step[] = [
	{
		title: 'Pick your screen',
		body: [
			'Open Rec. Under Screen, pick a display, then choose Entire display or one window. The preview shows what your recording will look like.'
		],
		alt: 'Choosing the Slides window from the list under Screen in the Rec sidebar.'
	},
	{
		title: 'Add your camera',
		body: [
			'Under Scene, click Screen + Cam. Pick a shape, then drag yourself to any corner of the preview. Skip this step to record only your screen.'
		],
		alt: 'Clicking Screen + Cam, picking the squircle shape, then dragging the camera to the bottom right corner of the preview.'
	},
	{
		title: 'Check your sound',
		body: [
			"Talk, and watch the Mic meter move. If it's too quiet, drag the slider under it to the right. The speaker button mutes it."
		],
		alt: 'Dragging the Mic fader under the preview up to +6 dB while its meter moves.'
	},
	{
		title: 'Press ⇧⌘R',
		body: ['Rec starts recording, whichever app you have open. Press ⇧⌘R again when you want to stop.'],
		alt: 'Pressing Shift, Command and R. The preview gets a red border and the timer starts.'
	},
	{
		title: 'Find your file',
		body: ['Click Reveal Last to show the recording in Finder. Rec saves to your Movies folder, and you can change that in Settings.'],
		alt: 'Clicking Reveal Last, and the finished file with its video track and three audio tracks.'
	}
];

export const STREAM: Step[] = [
	{
		title: 'Copy your stream key',
		body: [
			'Find it in ',
			{ text: 'YouTube Studio', href: 'https://studio.youtube.com' },
			' under Create, Go live, Stream. It has its own page on ',
			{ text: 'Twitch', href: 'https://dashboard.twitch.tv/settings/stream' },
			' and ',
			{ text: 'Kick', href: 'https://dashboard.kick.com/channel/stream' },
			'. For X, make a source in ',
			{ text: 'Live Studio', href: 'https://x.com/i/live-studio' },
			'. YouTube can take up to 24 hours to allow your first stream, so do this a day early.'
		],
		alt: "A hidden stream key on a platform's website, and a click on Copy."
	},
	{
		title: 'Turn on your platforms',
		body: [
			'In Rec, scroll down to Stream and switch on YouTube, Twitch, Kick or X. Turn on more than one and Rec streams to all of them. Add Server takes any other RTMP or WHIP address.'
		],
		alt: 'The Stream section of the Rec sidebar with YouTube on, and Twitch being switched on.'
	},
	{
		title: 'Save each key',
		body: [
			"Paste the key and click Save. Rec keeps it in your Mac's Keychain, so you do this once. Anyone with the key can stream to your channel, so don't show it on screen."
		],
		alt: 'Pasting a stream key for YouTube and then Twitch, and saving each one to the Keychain.'
	},
	{
		title: 'Click Go Live',
		body: [
			'Set your title on the platform first. YouTube puts you on air as soon as Rec connects, so set the stream to Private there for a practice run. On X, also press Go Live in Live Studio.'
		],
		alt: 'Clicking Go Live on 2 Destinations. YouTube and Twitch both connect and show a red dot.'
	},
	{
		title: 'Watch it, then stop',
		body: [
			'Each platform shows its time and bitrate, and any frames it dropped. Press ⇧⌘R if you want a recording too. Stop Streaming ends every stream.'
		],
		alt: 'The live time and bitrate for YouTube and Twitch, then a click on Stop Streaming.'
	}
];
