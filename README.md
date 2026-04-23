# Live-ASCII

A Live2D Cubism model renderer for terminal. It also supports face tracking and OpenAI-powered text chat with simple Live2D-style reaction animation.

![showcase](./showcase.gif)

## Requirements

You must have the Live2D Cubism SDK Core library: [Live2D Cubism SDK](https://www.live2d.com/en/sdk/about/).

Create a `.env` file in the project root:

```env
# Required
CubismSDKDir=/path/to/your/CubismSDK/Core/lib

# Optional: override library name if needed
LibName=Live2DCubismCore

# Optional: enable terminal chat with OpenAI
OPENAI_API_KEY=sk-...
OPENAI_MODEL=gpt-4.1-nano

# Optional: customize behavior
OPENAI_SYSTEM_PROMPT=You are a friendly Live2D character chatting in a terminal. Reply in natural Japanese.
OPENAI_BASE_URL=https://api.openai.com/v1/responses

# Optional: enable YouTube Live comment input
YOUTUBE_API_KEY=xxx...
YOUTUBE_LIVE_VIDEO_ID=xxx...
YOUTUBE_POLL_INTERVAL_MS=5000
```

## Usage

```bash
cargo run --release -- ./path/to/model.model3.json
```

You can download and try Live2D sample model [here](https://www.live2d.com/en/learn/sample/).

```bash
# Run with camera tracking enabled
cargo run --release -- ./path/to/model.model3.json --camera
```

Note: *For face tracking, ensure [OpenSeeFace](https://github.com/emilianavt/OpenSeeFace) is running and sending data to the default UDP port (`11573`).*

## OpenAI Chat

If `OPENAI_API_KEY` is set, the app shows a chat panel in the terminal.

- Press `i` to start typing a message.
- Press `Enter` to send the message.
- Press `Esc` to cancel input mode.
- While waiting for a response, the avatar performs a small "thinking" motion.
- While the assistant reply is being revealed, the avatar performs a simple talking animation by driving model parameters directly.

Current chat behavior is intentionally minimal:

- text only
- no audio output
- no voice-based lip sync
- simple parameter-based talking animation instead of dedicated motion files

## YouTube Live Input

If `YOUTUBE_API_KEY` and `YOUTUBE_LIVE_VIDEO_ID` are set, the app also polls YouTube Live chat and feeds comments into the terminal chat.

- `YOUTUBE_LIVE_VIDEO_ID` accepts either a raw video id or a YouTube live URL.
- On startup, the first fetched batch is treated as history and ignored.
- After that, each polling cycle keeps only new `textMessageEvent` comments.
- One random new comment is selected per cycle, and the rest are discarded.
- Seen YouTube message IDs are tracked in memory only for the current session to avoid duplicate replies.

## Basic Operations

- Arrow keys: move the model
- `+` / `-`: zoom in / out
- `q`: quit
- `i`: open chat input

If you provide a `model_name.live.json`, its hotkeys continue to work while chat input is not active.

## Interactions

To interact with the app using hotkeys, write a `model_name.live.json` file and place it in the same folder as your `model_name.model3.json`.

Example:

```json
{
  "Version": 1,
  "Name": "your_model_name",
  "Hotkeys": [
    {
      "Action": "Open/Close Motion Panel",
      "Triggers": {
        "Trigger1": "M",
        "Trigger2": "",
        "Trigger3": ""
      }
    },
    {
      "Action": "Open/Close Debug Panel",
      "Triggers": {
        "Trigger1": "D",
        "Trigger2": "",
        "Trigger3": ""
      }
    },
    {
      "Action": "Enable/Disable Physics",
      "Triggers": {
        "Trigger1": "P",
        "Trigger2": "",
        "Trigger3": ""
      }
    },
    {
      "Action": "Open/Close Camera",
      "Triggers": {
        "Trigger1": "C",
        "Trigger2": "",
        "Trigger3": ""
      }
    }
  ]
}
```

Typical hotkey ideas:

- open / close motion panel
- open / close debug panel
- enable / disable physics
- open / close camera
- toggle expressions

## Development Check

If you only want to verify Rust-side compilation and do not have the real Cubism library path ready yet, you can still check the code with:

```bash
CubismSDKDir=/tmp cargo check
```

To actually run the app, you still need a valid `CubismSDKDir`.

## Features in future

- Separate live2d framework to a crate.
- Support processes interaction.
- Enable multiply expressions.
