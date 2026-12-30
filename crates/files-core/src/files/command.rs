//! Shared Files command IDs and keyboard shortcuts. Commands that need shell file operations
//! are deliberately represented here before those operations exist, so keyboard, context menu
//! and accessibility can share one model without fake behaviour.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileCommand {
    Open,
    NavigateBack,
    NavigateForward,
    NavigateUp,
    FocusFilter,
    FocusLocation,
    SelectAll,
    Refresh,
    Copy,
    Cut,
    Paste,
    Rename,
    Delete,
    DeletePermanently,
    NewFolder,
    CopyPath,
    OpenInTerminal,
    RevealInExplorer,
    OpenInExplorer,
    Properties,
    ExtractHere,
    ExtractToFolder,
    CompressZip,
}

impl FileCommand {
    /// Map a virtual-key chord to one intent. Modifier combinations not listed are rejected.
    pub fn shortcut(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<Self> {
        if alt && !ctrl && !shift {
            return match vk {
                0x25 => Some(Self::NavigateBack),
                0x27 => Some(Self::NavigateForward),
                0x26 => Some(Self::NavigateUp),
                _ => None,
            };
        }
        if ctrl && !alt {
            if shift {
                return match vk {
                    0x43 => Some(Self::CopyPath),
                    0x4E => Some(Self::NewFolder),
                    _ => None,
                };
            }
            return match vk {
                0x41 => Some(Self::SelectAll),
                0x43 => Some(Self::Copy),
                0x46 => Some(Self::FocusFilter),
                0x4C => Some(Self::FocusLocation),
                0x56 => Some(Self::Paste),
                0x58 => Some(Self::Cut),
                _ => None,
            };
        }
        if !ctrl && !alt {
            if shift && vk == 0x2E {
                return Some(Self::DeletePermanently);
            }
            if shift {
                return None;
            }
            return match vk {
                0x2E => Some(Self::Delete),
                0x71 => Some(Self::Rename),
                0x74 => Some(Self::Refresh),
                _ => None,
            };
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specified_shortcuts_map_to_distinct_commands() {
        let cases = [
            (0x4C, true, false, false, FileCommand::FocusLocation),
            (0x46, true, false, false, FileCommand::FocusFilter),
            (0x41, true, false, false, FileCommand::SelectAll),
            (0x25, false, false, true, FileCommand::NavigateBack),
            (0x27, false, false, true, FileCommand::NavigateForward),
            (0x26, false, false, true, FileCommand::NavigateUp),
            (0x71, false, false, false, FileCommand::Rename),
            (0x2E, false, false, false, FileCommand::Delete),
            (0x2E, false, true, false, FileCommand::DeletePermanently),
            (0x43, true, false, false, FileCommand::Copy),
            (0x58, true, false, false, FileCommand::Cut),
            (0x56, true, false, false, FileCommand::Paste),
            (0x4E, true, true, false, FileCommand::NewFolder),
            (0x43, true, true, false, FileCommand::CopyPath),
            (0x74, false, false, false, FileCommand::Refresh),
        ];
        for (vk, ctrl, shift, alt, want) in cases {
            assert_eq!(FileCommand::shortcut(vk, ctrl, shift, alt), Some(want), "vk={vk:#x} ctrl={ctrl} shift={shift} alt={alt}");
        }
    }

    #[test]
    fn modifier_precedence_and_unintended_chords_are_rejected() {
        assert_eq!(FileCommand::shortcut(0x2E, false, true, false), Some(FileCommand::DeletePermanently));
        assert_eq!(FileCommand::shortcut(0x4E, true, true, false), Some(FileCommand::NewFolder));
        assert_eq!(FileCommand::shortcut(0x4E, true, false, false), None);
        assert_eq!(FileCommand::shortcut(0x43, true, true, false), Some(FileCommand::CopyPath));
        assert_eq!(FileCommand::shortcut(0x25, false, false, false), None);
        assert_eq!(FileCommand::shortcut(0x25, true, false, true), None);
        assert_eq!(FileCommand::shortcut(0x71, false, true, false), None);
        assert_eq!(FileCommand::shortcut(0x71, true, false, false), None);
        assert_eq!(FileCommand::shortcut(0x71, false, false, true), None);
        assert_eq!(FileCommand::shortcut(0x41, false, false, false), None);
        assert_eq!(FileCommand::shortcut(0x4C, false, false, false), None);
    }
}
