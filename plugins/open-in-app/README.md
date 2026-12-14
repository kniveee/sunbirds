# Open in App

Automatically opens supported service links in their native Windows apps when they are clicked in Discord, without requiring a context-menu selection. The message context menu remains available as a manual fallback.

Supported integrations: Spotify, Steam, Epic Games, Tidal, and Apple Music. Each integration can be toggled independently in plugin settings. Spotify and Steam short links can still be opened manually through the message menu; the automatic Windows shell interception only rewrites canonical service URLs.

The Windows desktop host is patched at its `ShellExecuteW` boundary. The plugin holds the host interception only while it is loaded, and the per-service settings determine which domains are rewritten.
