# Neoism Mobile

To pair another desktop, open the computer dropdown in Chats and click the copy icon beside **This computer**. On the other desktop, choose **Pair**, leave **System** selected and paste the link into **Pairing link**. Both devices need to be on the same Tailscale network. The single-use link grants access to chats on the host, not just the open project or the full Workspace interface.

## Mac nightly candidate (local only)

Run `python3.13 scripts/build-rune-release.py --chat-first` from the repo root to package the chat-first desktop as `Neoism.app` without publishing. Use a modern Python rather than the system Python 3.9 on macOS. The candidate uses the existing Neoism icon, executable, bundle identity, and updater layout. `NEOISM_WORKSPACE_UI=1` opens the full Workspace UI from the same binary; direct CLI file opens also keep the Workspace path for now. No separate Workspace installer is required.

### Nightly promotion checklist

1. Pin one candidate commit on top of `main` and assign a new version newer than the published nightly. Dispatch `release-neoism.yml` with `chat_first=true`, `platform=all`, and `source_ref` set to that commit. The workflow builds the chat-first default on macOS, Windows and Linux; ordinary releases keep their existing default. No separate Workspace installer is required.
2. Verify the packaged Mac app's icon, bundle identity, signing and notarization. Launch it from Finder into a clean profile and check bundled daemon startup, direct file and folder opens, and saved chats and preferences. Verify the runtime and updater helper from the extracted archive; a loose debug executable does not contain the helper.
3. Rehearse an upgrade from the last shipped nightly and a rollback on a disposable installation. Retain the previous complete bundles, their checksums and source commit, and a pre-upgrade copy of the profile and databases. Verify the restored app can open saved chats.
4. Publish only after explicit approval and after all platform artifacts and checksums are staged together. A `nightly.*` release is visible to ordinary nightly clients, and the updater does not fall back if the newest nightly lacks their platform asset. Keep stable unchanged. Verify `neoism update --nightly` on a disposable install after publication.

The phone surface reuses Rune's agent transcript, activity indicator, composer controls, and workspace daemon connection. The Chats button toggles a sidebar with desktop's search and project grouping. Choose a device from the dropdown just below search; there is no separate workspace-selection step. Use **+ > Photo** in an existing chat to open the native picture picker. The app has no terminal, editor, or general-purpose file browser. It does not start a daemon on the phone.

On the desktop preview, `Alt+E` shows the searchable Workspace file tree, `Alt+C` switches that sidebar back to Chats, and `Alt+T` opens a Workspace block terminal. File links open in the Workspace editor, including its animated cursor and smooth arrow-key scrolling. Choose a header style and enable content and workspace tabs independently in **Settings > Layout**. The tabs sit between the header controls, with the chat title below them. `Ctrl+Tab` cycles open content, and `Alt+1` through `Alt+9` switch workspaces, even with the tab bars hidden. **Settings > Vim & Cursor** controls Vim editing and the Mac Liquid Glass cursor without changing chat typing.

On first launch, connect the desktop (macOS, Windows, or Linux) and phone to the same tailnet. From a local workspace in desktop Neoism, click the QR icon at the top left on Windows or the top right on macOS and Linux. Select **Scan QR Code** in Neoism Mobile; scanning the one-time code pairs immediately. In the Mac preview, select an image of the desktop QR code; in the iOS Simulator, paste the invite into **Pairing link** and select **Pair device**. Older device invites and password-protected Fast Servers still ask for their password. The phone remembers verified devices and retries the last connection on launch or after an interruption. **Choose device** is below search in Chats.

## Preview

To forget a saved system, open **Chats > Choose device**, tap the trash can to its right, and confirm **Forget system**. This removes the connection from this phone, not the chats or files on the host.

From `rune/app`, build the desktop binary and run the local browser viewer:

```sh
./build.sh build --locked --bin neoism-rune
python3 mobile/preview.py
```

Open [http://127.0.0.1:4173](http://127.0.0.1:4173). The viewer renders the real Rune UI with sample data, not a separate web chat client. Switch screens and sizes from the toolbar. After editing Rune code, rebuild the binary and click **Refresh render** without restarting the viewer.

In **Welcome**, click the wordmark or **Replay splash** to see the desktop wordmark effect rendered by Rune. **Settings** previews the phone's theme gallery. In the app, open **Chats > Settings** to apply any desktop palette; the choice is saved on the device, not on the host.

In **Chats > Settings > Backgrounds**, select **Upload** next to **None** in the gallery to choose a picture file on the Mac preview or pick one from Photos on iOS. The page previews the picture behind sample chat text. **Show in chats** turns it off without forgetting the picture. Opacity, blur, pixelation, dithering, and fit are saved on this device.

To render a standalone screenshot:

```sh
./build.sh build --locked --bin neoism-rune
bin="${CARGO_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/neoism-rune-target}/debug/neoism-rune"
NEOISM_MOBILE=1 NEOISM_RUNE_OFFLINE=1 "$bin" --scene chat --size 390x844 --scale 2 --at 1 --snap /tmp/neoism-mobile-chat.png
```

Replace `chat` with `welcome`, `history`, or `models` to render another screen. For a fully interactive phone-sized Rune window on the Mac, run `NEOISM_MOBILE=1 NEOISM_RUNE_OFFLINE=1 "$bin" --scene chat --size 390x844`. Click the hamburger to test the drawer or focus the composer and type `/` to test the shared command picker. Omit `NEOISM_RUNE_OFFLINE` and `--scene chat` to test first-launch pairing against a shared workspace.

On Apple silicon, install `aarch64-apple-ios-sim` for the pinned Rust toolchain and run `bash mobile/simulator.sh booted` to build, install, and launch on the booted iOS Simulator. Open Simulator with `open -a Simulator`; no Xcode project is needed. To test with sample data, relaunch with `SIMCTL_CHILD_NEOISM_RUNE_OFFLINE=1 xcrun simctl launch --terminate-running-process booted ai.neoism.mobile --scene chat`. Native keyboard behavior still needs device verification.

## Physical iPhone

For TestFlight, use `bash mobile/device.sh --app-store BUILD_NUMBER /path/to/AppStore.mobileprovision 'Apple Distribution: ...'` from `rune/app`. Use an App Store Connect provisioning profile for `ai.neoism.mobile` and a build number not previously uploaded for this version. This produces an optimized, signed `.ipa` for Transporter and does not install it on a phone.

For on-device performance comparisons, pass `--release` as the first argument to `mobile/device.sh`. This builds an optimized app with the same bundle ID, so a development-signed install updates the app in place without restarting the host daemon.

Device-wide pairing uses the host's chat catalog and models across projects; provider sign-in stays on the host. Keep the one-time QR private: anyone who can reach the host and scan it before it expires can pair. If the desktop says quick pairing is unavailable, follow its daemon update or Tailscale instructions before generating a new code. Fast Server links are still supported as single-workspace invites.

Install the `aarch64-apple-ios` target for the pinned Rust toolchain. From `rune/app`, run `bash mobile/device.sh` to build an iPhoneOS bundle without provisioning, or `bash mobile/device.sh /path/to/development.mobileprovision 'Apple Development: …' DEVICE` to sign, install, and launch. The development profile must cover `ai.neoism.mobile`, the selected signing certificate, and the phone. Unlock the connected phone, trust the Mac, and enable Developer Mode. Use `xcrun devicectl list devices` to obtain its identifier. USB is for installation only; use the Fast Server QR code above to connect to the desktop workspace over the network.

Both native build scripts compile the app icon from the shipping `misc/macos/neoism.icns`; there is no separate mobile artwork to update. To check a bundle without installing or launching, use `assetutil --info "$bundle/Assets.car"` and `plutil -extract CFBundleIcons xml1 -o - "$bundle/Info.plist"`.

## Scroll timing diagnostics

Use an optimized physical-device build for scroll performance. `RUNE_TRACE_IOS_SCROLL=1` reports touch delivery, drawable acquisition, display-link callbacks, consumed ticks, and actual Metal presentation timestamps. Launch with `DEVICECTL_CHILD_RUNE_TRACE_IOS_SCROLL=1 xcrun devicectl device process launch --terminate-existing --console --device DEVICE ai.neoism.mobile`. This relaunches the app; run it only when the tester is ready. Zero presentation timestamps represent discarded drawables, not displayed frames. Compare frame intervals within the same drag and coast, excluding idle gaps, and report hitches as well as throughput. A successful build, requested 120 Hz, or a 120 Hz callback is not proof of displayed 120 FPS.

The iOS display link uses default run-loop mode to match winit's event observers. Delivered ticks draw directly, without going through another UIKit `drawRect` request. Startup preserves ordinary redraws until the first tick. A watchdog detects a stalled link and leaves it unpaced for the rest of the interaction, rather than repeatedly pausing and restarting it. `RUNE_IOS_DISABLE_DISPLAY_LINK=1` permits an explicit same-build comparison; it is not the default. The scheduler lifecycle tests can run independently of the vendored shader test fixtures: `rustc --edition 2024 --test ../vendor/rune/crates/rune/src/window/ios_pacing/state.rs -o /tmp/neoism-ios-pacing-tests && /tmp/neoism-ios-pacing-tests` from `rune/app`.

See Apple's [ProMotion guidance](https://developer.apple.com/documentation/quartzcore/optimizing-iphone-and-ipad-apps-to-support-promotion-displays). The system chooses the actual refresh rate and may lower it for thermal or power reasons; high-refresh opt-in and the display link do not override those limits.

Physical iPhone 17 Pro Max verification after the direct-tick correction: a 55-second capture recorded 29 touch starts, 339 moved samples, and 1,705 display-link callbacks, all consumed at reported 8.33 ms periods. Within touch/coast windows (through 0.8 seconds after a delivered touch), 1,867 actual presentation intervals had median 8.33 ms, p95 16.67 ms and maximum 41.67 ms. Drawable acquisition had median 0.92 ms, p95 1.25 ms and maximum 9.90 ms. No scheduler-stall recovery was logged. This confirms high-refresh frame delivery, not hitch-free or sustained 120 FPS; the earlier 60 Hz baseline and this capture are manual gestures, not a controlled benchmark replay. The console command ended at its configured timeout, after printing the summary.

## Design references

- [T3 Code's public native client](https://github.com/pingdotgg/t3code/tree/main/apps/mobile): searchable sessions, a compact composer, and keyboard-aware layout. Use the inbox and composer patterns, not the thread header's desktop tool shortcuts.
- [Official OpenCode Mobile](https://opencode.ai/mobile): minimal thread layout and a short-lived host pairing link. The official product assets and host pairing code are public; a native phone client source tree was not verified.
- [Community OpenCode Mobile](https://github.com/alvarolorentedev/opencode-mobile): a separate source reference for keyboard avoidance and manual connection setup. Its permanent Terminal and Projects tabs are intentionally out of scope for Neoism Mobile.