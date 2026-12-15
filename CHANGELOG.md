# Changelog

## v1.1.2 (2026-12-16)

A pre-release that lets Android 17 start on ARM64 PCs again.

### ARM64 PCs
- Fixed Android 17 never finishing its start on ARM64 PCs with 1.1.1. Its image carried a
  Bluetooth app with a library for x64 processors only, so Android's system process ended
  again and again. Android 16 images and x64 PCs were not affected.
- Making an Android image now fails when any app, program or library in it is built for
  another processor.

### Games and windows
- The key map editor's panels, buttons and lists line up, words are no longer split inside
  buttons, and its panel stays above the shortcut line at 200% scaling.
- Minimize, maximize, close and the back arrow can be seen in a window that is not active.

## v1.1.1 (2026-12-15)

A pre-release that prepares the next feature release. It adds controllers and key mapping
for games, Bluetooth, a portable mode and rules for managed PCs, and it fixes input, video,
windows and disk use.

### Games
- Play touch-only games with the keyboard, the mouse or a controller. Press `Ctrl+Shift+E` in
  a game, or choose Key mapping in its window menu, and place controls over the game. A key
  map belongs to one app and is off until you turn it on.
- Twelve kinds of control: tap, hold, repeat, joystick (fixed, floating or 8-way), mouse view,
  aim and fire, skill cast, swipe, scroll or zoom, tilt, skill wheel and macro. A control can
  have several keys, mouse buttons, the wheel or controller buttons, and its own size,
  opacity and name.
- Edits are kept only when you save them (`Ctrl+S`). Esc cancels them and closes the editor,
  undo and redo work until it closes, and a key used by two controls is marked.
- Each app can have several profiles, started from a shooter, MOBA, action RPG or empty
  preset, and each profile can be exported to a file and imported.
- Six designs draw the controls: SF, Tactical, Fantasy, Neon, Casual and Arcade. Choose one
  for every app or one for each app.
- The title bar of an app with a key map has buttons for the map, its hints, the editor and
  help. `Ctrl+Shift+K` turns the map on or off, `Ctrl+Shift+H` shows or hides the hints, and
  `Ctrl+Shift+M` turns the mouse view on or off.
- The Games page lists the connected controllers with their connection and battery, tests
  their buttons and vibration, and can keep a controller away from Android.
- The Keep game focus list shows only games and the apps you add.
- `dsa keymap` and `dsa gamepads` cover this from the command line, and `dsa key` presses
  keys in an app without moving the focus to it.

### Mouse, keyboard and touch
- The mouse reaches Android as a real mouse. The wheel scrolls in parts of a notch, and
  games that capture the pointer get its movement.
- Clicks no longer do nothing where an app's hidden scroll bar lies, as in WhatsApp.
- On Windows, a key held in a game reaches it as a held key, so Space jumps in Minecraft.
  Before, letters and Space came as an instant press when no text field had the focus.
- The settings app scrolls by touch and smoothly with a touchpad, and its text wraps with the
  window.

### Windows and title bars
- Chrome, Chromium and Firefox show their tabs in the title bar, like a desktop browser.
  "Draw in the title bar" turns this on or off for each app.
- In full screen, the pointer at the top edge no longer brings out the title bar, so it does
  not cover a game. Alt shows it. "Title bar at the top edge" brings the old behaviour back,
  for every app or for one.
- A touch or pen swipe down from the top edge also shows the title bar in full screen.
- An app that opens in full screen no longer keeps its title bar on the screen.
- An app opened from the settings app, the APK installer, File Explorer, a notification or
  the command line opens in front.
- Android's system dialogs, such as "App isn't responding", open as windows of their app and
  no longer block the input of every other app.
- The minimize, maximize and close buttons move together with the window's edge while it is
  resized, and a maximized window no longer stays on its old frame.
- A window that turns or fills the screen for one screen of an app returns to its size when
  that screen closes, without restarting the app's other screens.
- Web pages in Chrome are drawn at the right size on a monitor of another scale.
- An app's icon in the title bar is drawn whole. It gets a pale plate only when it would
  vanish against the bar and has no background of its own.
- Games whose picture froze until the window was resized keep drawing.
- Context menus on Windows follow the Windows 11 look.

### Start, stop and the tray
- DSA has its own icon in the notification area. It shows Android's state, opens the settings
  app, and has Stop all and Start. Stop all ends the window manager and the renderer too.
- "Start Android at sign-in" is a setting of each user, on by default. When it is off,
  Android starts with the first app you open.
- Stopping Android lets it shut itself down first, so its last writes are not lost.
- The Apps and Widgets pages no longer start a stopped Android. The Apps page shows the apps
  Android last listed.
- The window shown while Android starts is sharp on high-DPI monitors, fills its whole area
  with the animation, and shows an Android robot as its icon. The About page can play the
  animation.

### Notifications and widgets
- On Windows, notifications show the app's own icon, a progress bar that moves in place,
  large pictures, conversations with their senders, groups and the time. Manage
  notifications opens the app's notification settings.
- Notifications that ask to alert only once do so, and Android's Do Not Disturb is followed.
- Widget stacks hold several widgets in one place. Make one from a widget's menu or by
  dropping one widget on another, and switch with the wheel, a swipe or the arrow keys.
- A widget is edited in place, inside a frame with corner handles and a small card of
  actions.

### Devices, sound and printing
- Bluetooth (Windows only): Android apps find, pair with and use the PC's Bluetooth devices,
  also in the background, and can act as a Bluetooth LE device themselves. Windows keeps the
  adapter, and headphone sound stays with Windows. Bluetooth runs only while an app uses it.
- Android plays sound on the speakers the output device has, up to 7.1, and follows a change
  of device.
- Printing opens one dialog, the computer's own. On Windows, pages reach the printer as text
  and shapes instead of pictures.
- Android apps can use the PC's magnetometer, barometer, proximity and hinge sensors, where
  the PC has them.
- Apps no longer show upside down when a 2-in-1 PC is turned, and sensor axes follow the
  screen.
- The mouse pointer no longer shows the busy circle every few seconds while DSA runs.

### Graphics and video
- Firefox videos show moving pictures instead of only playing their sound, and game intro
  videos that stopped on a black screen play.
- Playing video takes less work for each picture, and Chrome's video no longer turns black
  when a picture is late.
- Vulkan apps see all of the GPU's memory instead of at most 2 GiB, and the path from Android
  to the GPU makes fewer copies and wakeups.

### Memory, disk and idle use
- Graphics memory shared with Android grows when apps need it and goes back to Windows when
  they do not. On a PC that refuses this, DSA uses a fixed size as before.
- DSA no longer compiles the apps you open ahead of time in full. It was meant to save memory
  and cost memory instead. Apps compiled that way go back to Android's own way while idle.
- DSA waits for events instead of looking again on timers, so an idle Android and its widgets
  wake the PC less. Idle memory goes back when Android has freed some, not every minute.
- On Windows, Android shows the size and free space of the PC's drive as its own. Its disk
  file grows with use, and space Android no longer uses goes back to the drive.
- The rows of the settings app's memory page add up to its total.

### Security and managed PCs
- Your PC sign-in is Android's screen lock. Apps that ask for a fingerprint or the device
  credential are answered by Windows Hello or your Windows password. With a local account
  that has no Windows Hello or PIN, Android has no lock. A lock set inside Android before is
  not moved over: the troubleshooting guide says what to do.
- DSA checks the signatures of the Android image and its kernel before every start, and
  refuses one that was changed.
- Apps that ask for an attested key get one instead of an error.
- Root requests check that it is you: when another account approved the request, Windows Hello
  asks you as well. You can also choose that only you approve, after an administrator allows
  it once.
- App installs can be limited to stores or to a list of signers, under Advanced, Management
  or with `dsa settings set install-policy open|no-sideload|allowlist`.
- Organizations can set this and lock root access, developer mode, the stores and Google Play
  through Group Policy. The templates come with DSA.
- The program folder is protected wherever you install DSA. Before, in a folder outside
  Program Files, other users of the PC could replace the DSA service's program.

### Install, updates and portable mode
- Portable mode (Windows only): `dsa-portable-<version>.zip` keeps the Android image, settings
  and every user's data in one folder that you can move to another drive or PC. The drive
  must be NTFS, and installing DSA on each PC needs an administrator. Keep the recovery key
  it shows: another PC asks for it.
- Setup can choose where each user's DSA folder is (`UserDataFolder` on the command line).
- Every cancel in setup stops it, and the question about virtualization has three answers:
  turn it on and install, install without it, or cancel.
- The settings app and the APK installer run on the .NET Framework that Windows has, so DSA
  ships no .NET of its own. On ARM64 this needs .NET Framework 4.8.1, and setup says so
  before it changes anything.
- A fault of the PC no longer marks an Android image as failed, an image that cannot start no
  longer blocks newer ones, and a failed first update goes back to the installer's image.

### Apps and stores
- microG is a new choice among the alternative stores, for apps that need Google Play
  services without Google Play: `dsa stores install microg`. It cannot be installed beside
  Google Play.
- Google Play sign-in works on Android 16: its Play services now come from the Android 17
  package. An existing install is renewed by itself and then asks for a restart.
- One APK may be up to 8 GiB instead of 2 GiB.
- An app opened right after it is installed gets its window.
- ARM apps on x64 PCs: fixed an endless loop that kept PUBG Mobile at "Starting...", apps
  with an encrypted SQLCipher database open it, and games that wait on graphics sync objects
  do less work for each frame.

### ARM64 PCs
- Fixed two faults that stopped Android from starting on ARM64 PCs, reported on a Snapdragon X
  laptop.
- On Adreno X1 GPUs, apps no longer fail for want of graphics memory, and the renderer no
  longer restarts again and again.

### Linux and macOS
- Both hosts have controllers, key mapping, the notification area or menu bar icon, sound up
  to 7.1 and the new print path. Linux also lends the new sensors.
- Releases carry preview packages: `.pkg` and `.dmg` for macOS on Apple silicon, `.deb` and
  `.rpm` for Linux on x64 and ARM64. The macOS files are not notarized.
- Both hosts are still in development.

## v1.1.0 (2026-11-30)

The first feature release after 1.0, focused on memory, windows across monitors, and the
apps and screens Android shows.

### Memory
- Android gives more of its idle memory back to Windows: the idle reclaim repeats after the
  last app closes, an idle VM's working set is emptied every minute, and pages that stay
  cold in compressed memory are written to an encrypted disk of their own.
- With apps open, Android keeps less file cache and moves cold app memory into compressed
  memory, and it backs off when an app reads that memory straight back, so shown apps stay
  smooth.
- The VM grows only for a need that reclaim and compressed memory cannot absorb.
- A smaller guest kernel and image: the kernel is sized for the VM, Google Play services'
  Bluetooth, location assistance and debug services stay off, and an Android service that
  kept waking the idle guest is no longer started.
- Graphics memory goes back sooner: idle windows, closed apps and idle WebViews free their
  GPU memory, each window uses smaller buffers, stalled video decoders are released, the
  host composes video itself, and the window manager and renderer let go of the GPU while no
  window is open.
- An app's window program no longer makes a GPU device of its own, and a minimized window
  gives its memory back.
- Desktop widgets that draw the same either way are drawn without the GPU.
- DSA holds next to nothing while Android is stopped.
- The DSA settings app and the APK installer use much less memory.
- `dsa memory` counts every DSA process once and names more of Android's memory,
  `dsa memory snapshot -o <file.zip>` saves one moment's memory for a report, and every row
  of the settings app's memory page says what it is.

### Windows
- An app keeps its size to the eye when its window moves between monitors of different
  scales, and shows its next frame at once after the move.
- With App scaling, a task takes the new monitor's density once the move ends, keeping the
  window's size.
- System (forced) scaling (`dsa app-window <package> --dpi-scaling system-forced`) gives
  the app the new monitor's density without relaunching it: its views are rebuilt at the new
  density and its state is kept. Its overlays are drawn at the density of the monitor they
  are on.
- An app opens on the monitor it was last closed on, at the size it opens with, and a window
  reopened on a lower-scale monitor comes back at the size it closed at.
- Android's display grows for the monitors connected when a window opens, so a maximized
  window on a large secondary monitor is drawn whole. Any strip the app cannot cover is
  filled with the app's colour.
- A left or top edge drag keeps the opposite edge in place, and a window keeps the size it
  was let go at.
- Snap Layouts open when the pointer rests on the maximize button, also on a restored
  window, and a snapped window keeps the place Windows gave it.
- The app name in the title bar is smooth at every monitor scale.
- While a maximized or restored window waits for the app's next frame, the frame it already
  has is shown unstretched at the window's top left and the rest is filled with the app's
  colour, so the picture no longer jumps to the middle, squeezes, or shows the desktop
  through the window.
- The window shown while Android starts plays a drawn boot animation in a 16:9 window, then
  fades into the app.
- App windows stay open and keep drawing text and images when DSA's window manager restarts.
- Android's own screens, such as the Android version logo, open in a window.

### Default apps and system screens
- Clock, Calculator, Gallery, Camera, Music, Recorder and Files ship with DSA's design.
- Android's Settings, permission dialogs, package installer and share sheet follow DSA's
  design: cards, large titles and a full Material 3 colour scheme from DSA's blue.
- System Tracing in developer options and the Android version easter egg are back.

### Graphics, video and camera
- Video no longer flickers green (YouTube Shorts, Spotify Canvas), a decoder that runs out
  of buffers recovers, and host decoding has low latency, so videos that stayed black or
  stalled play.
- More graphics memory is shared with Android by default, so a large window needs no extra
  copy.
- The Camera app shows its preview, a photo of another shape than the preview is cropped at
  the centre instead of stretched, and Windows' camera light goes off as soon as the app
  lets the camera go.
- Fixed a YouTube crash in the Vulkan driver.

### Clipboard, widgets and games
- Images copied on either side can be pasted on the other.
- The widget picker groups widgets by app and shows previews.
- A new Games page in the settings app: with Keep game focus on, a game keeps running when
  another Android app's window takes the focus.

### Google Play and stores
- Apps from Google Play get images made for a phone's density, so they look sharp.
- Every app sees the memory the VM may grow to, so apps that refused to run on a small
  device now run, and Google Play sees the PC's installed memory.
- The settings app shows the Google device ID again, and says why when it is missing.
- Alternative stores: ONE store, Aurora Store and F-Droid install from the settings app
  (Advanced, Google Play) or with `dsa stores install onestore|aurora|fdroid`.

### ARM apps
- Google's ARM translator works again: its API 37 packages left out the library its
  translated code runs in, so ARM apps aborted at launch. If you fetched Google's translator
  before, run `dsa arm-translation fetch google` again.
- The notice about a 32-bit app shows every time such an app fails, and says what to
  install.

### Settings and command line
- The Start button becomes Restart while Android runs, and `dsa android restart --wait`
  restarts a running Android and returns once it runs again.
- When the hypervisor is not running because of a setting Windows can change (Virtual
  Machine Platform or the hypervisor launch type), the settings app and setup offer to fix
  it and restart.
- Installers ship per Android version: the default installer, and installers that stay on
  Android 17 or Android 16.
- The APK installer's window is only as tall as what it shows.
- Version numbers name the channel: a stable release is `X.Y.0`, a pre-release has a patch
  number above 0.

### Linux and macOS
- macOS: the arm64 guest boots on Apple's Virtualization framework, the installer and disk
  image carry DSA's design, opening DSA starts the settings app, macOS names DSA's background
  items DSA, task windows share the Windows window rules, and opening an app starts a
  stopped Android.
- Linux: the window shown while Android starts is named for screen readers and fades into
  the app's first frame.
- Both hosts are still in development and not released.

### Fixes
- Fixed what kept Android from starting on Windows 10 (reported on Windows 10 LTSC 21H2), and
  a failure of the host no longer marks an Android image as failed. An image marked failed
  before is tried again, and the reason is shown.
- Right after DSA is updated, apps opened from the Start menu run the updated window program
  from their first launch, even before Android has started.
- DSA never stops an app that is still in use, and a task stays its app's when a permission
  dialog becomes its first screen.
- A still app's window shows its content again after DSA's agent in Android restarts,
  instead of the starting screen.
- A stopped Android stays stopped when File Explorer looks at Android's files.
- Screen reader focus reaches Windows at once.
- The settings app no longer hangs the desktop while its memory page is open with an
  accessibility tool running.
- DSA's agent in Android no longer freezes when an app closes while the agent asks it about
  an accessibility event.

## v1.0.0 (2026-11-16)

The first stable release of Desktop Subsystem for Android™ (DSA) on Windows 11, x64 and ARM64.

### Android in its own VM
- Android 16 and 17 run in a dedicated lightweight VM created through the Host Compute
  Service, with DSA's own kernel (binder built in). The user's WSL is never touched.
- Idle memory goes back to Windows: Android dozes when no window is open, free pages are
  reported to the host, and closed apps' memory is reclaimed.
- Signed Android image and DSA updates; DSA updates have a stable and a pre-release channel.

### One window per Android task
- Every Android task is a native window with its own taskbar entry, icon and title bar,
  snap layouts, Alt+Tab and per-monitor density.
- App overlays, toasts and picture-in-picture appear as their own windows.
- Host text input through the Windows input method (TSF), with Korean composition inline.

### Graphics
- OpenGL ES through ANGLE and Vulkan remoted to the host GPU (gfxstream), with shared memory
  for host-visible buffers and video, GPU reset recovery, and a Dozen fallback for GPUs
  without native Vulkan.

### Desktop integration
- Start menu entries, notifications in the Windows notification center, drag and drop of
  files, an APK installer, desktop widgets, networking with the host's DNS.
- Optional ARM translation and an optional Google Play installer; DSA ships neither Google
  software nor a store.

### Settings and command line
- The DSA settings app in 14 languages, and the `dsa` command for everything it does.

### Not yet released
- Linux and macOS hosts are in development.

Android is a trademark of Google LLC.
