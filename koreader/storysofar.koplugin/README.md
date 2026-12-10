# StorySoFar KOReader Plugin (`storysofar.koplugin`)

Offline-first, spoiler-free recaps and character/object lookups directly inside KOReader on your Kindle or Kobo.

## Installation on Kindle / Kobo
1. Connect your e-reader to your PC via USB.
2. Copy the entire `storysofar.koplugin` folder into your KOReader plugins directory:
   - Kindle: `<Kindle>/koreader/plugins/storysofar.koplugin`
   - Kobo: `<Kobo>/.adds/koreader/plugins/storysofar.koplugin`
3. Restart KOReader.

## Setup & Usage
1. Make sure StorySoFar is running on your PC (`storysofar --host 0.0.0.0 --port 8000`).
2. Open a book in KOReader, tap the top menu → **Tools (wrench)** → **StorySoFar** → **Server URL...**, and enter your PC's LAN/Tailscale address (e.g. `http://192.168.1.42:8000`). Tap **Test & Save**.
3. **Automatic upload for new books**: Whenever you open an unlinked `.epub`, `.kfx`, or `.kfx-zip` book while online, the plugin checks your StorySoFar server and automatically uploads the book if it isn't on the server yet (starting background recap generation). You can toggle this behavior anytime under **Tools → StorySoFar → Auto-upload new books**, or upload manually via **Upload Book to Server**.
4. Tap **Sync with PC Server** to download the latest recaps. StorySoFar automatically matches the book (by Kosync `partial_md5`, ASIN/ISBN, or Title + Author) and caches `<book>.sdr/storysofar.sqlite` locally.
5. Once synced, everything works **100% offline** in airplane mode:
   - **Long-press any character or object name** while reading → tap **`StorySoFar: <Name>`** in the highlight popup to open their spoiler-free card immediately.
   - **Tools → StorySoFar → On This Page** lists every character/object appearing on the current page.
   - Bind **StorySoFar** actions to any KOReader gesture under **Settings → Taps and gestures → Gesture manager**.
