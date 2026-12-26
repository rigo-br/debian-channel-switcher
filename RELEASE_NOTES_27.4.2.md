# Debian Channel Switcher 27.4.2

## Fix

The enabled channel-selection card could appear blank in light GTK themes. The card uses a custom child layout and the `suggested-action` class could make its label and icon inherit a foreground color that blended into the card background.

The conflicting style is now removed from both channel cards. The existing sensitivity rules remain unchanged: from Testing, only the Sid action is enabled; from Sid, only the Testing action is enabled; mixed official sources allow both destinations.

## Scope

This release changes only GTK button presentation. APT source detection, signature verification, source rewriting and channel-switching logic are unchanged.

## Validation

The fix is based on the reported Debian Testing screenshot and the GTK styling logic in `update_channel_buttons()`. This environment does not have Cargo/Rust installed, so compilation and GUI rendering have not been independently rerun here. Verify the interface in the target VM after building from a clean extraction.
