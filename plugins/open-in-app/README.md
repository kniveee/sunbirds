# Open in App

Opens supported service links in their native desktop applications from the message context menu.

Supported integrations: Spotify, Steam, Epic Games, Tidal, and Apple Music. Each integration can be toggled independently in the plugin settings. Spotify and Steam short links are resolved before opening.

This first native port targets Windows desktop. It intentionally uses a message context-menu action rather than intercepting Discord's normal left-click handler; Sunbird's public plugin API does not currently expose that click callback. The connected-account profile shortcut from Vencord is not included in this initial port.
