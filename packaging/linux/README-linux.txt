OpenRoom - Linux packages
==========================

Three ways to run the desktop client. Pick one.

1) Debian / Ubuntu package (.deb)

   Install (use the version and architecture that are in the filename you
   downloaded, e.g. openroom-desktop_0.1.0_amd64.deb):

       sudo apt install ./openroom-desktop_0.1.0_amd64.deb

   Remove:

       sudo apt remove openroom-desktop

   This installs the binary to /usr/bin/openroom-desktop, the launcher entry to
   /usr/share/applications/openroom-desktop.desktop and the icon into the hicolor
   theme, so the app appears in the desktop menu.

2) Portable tarball (.tar.gz)

   Extract and run in place:

       tar -xzf openroom-desktop-0.1.0-linux-x86_64.tar.gz
       cd openroom-desktop-0.1.0-linux-x86_64
       ./openroom-desktop

   To add it to the applications menu, copy the bundled launcher and icon
   (adjust the Exec path in the .desktop file if you keep the tarball
   somewhere other than ~/.local/bin):

       install -Dm644 openroom-desktop.desktop ~/.local/share/applications/openroom-desktop.desktop
       install -Dm644 openroom-desktop.svg ~/.local/share/icons/hicolor/scalable/apps/openroom-desktop.svg

3) AppDir / AppImage

   The AppDir is a self-contained directory with AppRun at its root:

       ./openroom-desktop.AppDir/AppRun

   If an AppImage was built, make it executable and run it:

       chmod +x openroom-desktop-0.1.0-x86_64.AppImage
       ./openroom-desktop-0.1.0-x86_64.AppImage

Optional runtime pieces
-----------------------

Two optional components are loaded at runtime (dlopen). The app still starts
without them and degrades gracefully:

  * libpipewire-0.3-0  - the PipeWire camera, the system-audio loopback and the
                         XDG-portal screen share.
  * xdg-desktop-portal - screen share on Wayland.

Install them with your package manager if you want those features, for example:

       sudo apt install libpipewire-0.3-0 xdg-desktop-portal

The .deb lists both as Recommends, so apt pulls them in by default. A tarball
or AppDir install does not, and you add them yourself.
