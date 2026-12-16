//! The overlay's icons: path data from the free Hugeicons set (Stroke
//! Rounded, MIT; see `third_party/hugeicons/LICENSE.md`), the same paths
//! Clipster uses, plus a few drawn for Reverie in its Figma file, and a
//! parser for the SVG path syntax they're written in.
//!
//! Every icon is drawn in a 24 x 24 box, stroked with round caps and joins
//! or filled (`Icon::filled`), except the logo's two parts, which keep the
//! boxes they were drawn in (`Icon::view_box`).
//! The renderer turns each path into a Direct2D geometry once; this module
//! stays platform-independent so the parser is tested on any OS.
//!
//! To add an icon: copy the `d` attribute(s) of its paths from the
//! `@hugeicons/core-free-icons` package (or hugeicons.com), join them with
//! spaces, and add a variant below.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    /// `Cancel01Icon`.
    Close,
    /// `MinusSignIcon`.
    Minus,
    /// `PlusSignIcon`.
    Plus,
    /// `Folder01Icon`.
    Folder,
    /// `ArrowDown01Icon`: the soft chevron on a dropdown button.
    Chevron,
    /// `Tick02Icon`: the selected row in a dropdown list.
    Check,
    /// `Settings01Icon`: the gear that opens the settings menu.
    Settings,
    /// A beetle, for feedback and bug reports. Drawn for the app in the
    /// set's stroke style (not from Hugeicons).
    Bug,
    /// Two solid rounded bars, drawn for Reverie (not from Hugeicons). Filled,
    /// not stroked: see `filled`.
    Pause,
    /// `PlayIcon`'s rounded triangle, filled to match `Pause`.
    Play,
    /// A circled "i", drawn in the Figma file. Filled.
    Info,
    /// A handheld console, for the game chip. Drawn in the Figma file. Filled.
    Gameboy,
    /// `VolumeHighIcon`: the chime volume's mute button while the chime is
    /// heard.
    Speaker,
    /// `VolumeMute02Icon`: the same button while the chime is off.
    SpeakerMuted,
    /// `Download01Icon`: the header's update button.
    Download,
    /// The app's mark, from the Reverie design: 95 x 50. Filled.
    Logo,
    /// The word "Reverie" as outlines, from the same design: 297 x 52, its
    /// baseline at `WORDMARK_BASELINE`. Drawn only next to the mark, never
    /// as text. Filled.
    Wordmark,
}

/// The wordmark's baseline (the bottom of its "R"), in its box. Its
/// capitals reach the top of the box.
pub const WORDMARK_BASELINE: f32 = 50.4718;

impl Icon {
    pub const ALL: [Icon; 17] = [
        Icon::Close,
        Icon::Minus,
        Icon::Plus,
        Icon::Folder,
        Icon::Chevron,
        Icon::Check,
        Icon::Settings,
        Icon::Bug,
        Icon::Pause,
        Icon::Play,
        Icon::Info,
        Icon::Gameboy,
        Icon::Speaker,
        Icon::SpeakerMuted,
        Icon::Download,
        Icon::Logo,
        Icon::Wordmark,
    ];

    /// The width and height of the box the icon's path is drawn in.
    pub fn view_box(self) -> [f32; 2] {
        match self {
            Icon::Logo => [95.0, 50.0],
            Icon::Wordmark => [297.0, 52.0],
            _ => [24.0, 24.0],
        }
    }

    /// The icon's SVG path data, in its box (`view_box`).
    pub fn path(self) -> &'static str {
        match self {
            Icon::Close => "M18.9991 19L5 5.00098 M19 5L5.00092 18.999",
            Icon::Minus => "M20 12L4 12",
            Icon::Plus => "M12 4V20M20 12H4",
            Icon::Folder => {
                "M13.6656 6.49446H16C18.8284 6.49446 20.2426 6.49446 21.1213 7.37314C22 8.25182 22 9.66603 22 12.4945\
                 V14.5C22 17.3284 22 18.7426 21.1213 19.6213C20.2426 20.5 18.8284 20.5 16 20.5H8C5.17157 20.5 3.75736 20.5 \
                 2.87868 19.6213C2 18.7426 2 17.3284 2 14.5V8.99183C2 6.65409 2 5.48521 2.61604 4.67881C2.7778 4.46706 \
                 2.96706 4.2778 3.17881 4.11604C3.98521 3.5 5.15409 3.5 7.49183 3.5C8.16633 3.5 8.50358 3.5 8.81392 \
                 3.60442C8.8976 3.63257 8.97932 3.66623 9.05854 3.70518C9.35239 3.84965 9.59179 4.08719 10.0706 4.56227\
                 L10.8483 5.33389C11.4254 5.9066 11.714 6.19295 12.08 6.3437C12.446 6.49446 12.8525 6.49446 13.6656 6.49446Z"
            }
            Icon::Chevron => "M18 9.00005C18 9.00005 13.5811 15 12 15C10.4188 15 6 9 6 9",
            Icon::Check => "M5 14L8.5 17.5L19 6.5",
            Icon::Settings => {
                "M15.5 12C15.5 13.933 13.933 15.5 12 15.5C10.067 15.5 8.5 13.933 8.5 12C8.5 10.067 10.067 8.5 12 8.5\
                 C13.933 8.5 15.5 10.067 15.5 12Z\
                 M21.011 14.0965C21.5329 13.9558 21.7939 13.8854 21.8969 13.7508C22 13.6163 22 13.3998 22 12.9669\
                 V11.0332C22 10.6003 22 10.3838 21.8969 10.2493C21.7938 10.1147 21.5329 10.0443 21.011 9.90358\
                 C19.0606 9.37759 17.8399 7.33851 18.3433 5.40087C18.4817 4.86799 18.5509 4.60156 18.4848 4.44529\
                 C18.4187 4.28902 18.2291 4.18134 17.8497 3.96596L16.125 2.98673C15.7528 2.77539 15.5667 2.66972 15.3997 2.69222\
                 C15.2326 2.71472 15.0442 2.90273 14.6672 3.27873C13.208 4.73448 10.7936 4.73442 9.33434 3.27864\
                 C8.95743 2.90263 8.76898 2.71463 8.60193 2.69212C8.43489 2.66962 8.24877 2.77529 7.87653 2.98663\
                 L6.15184 3.96587C5.77253 4.18123 5.58287 4.28891 5.51678 4.44515C5.45068 4.6014 5.51987 4.86787 5.65825 5.4008\
                 C6.16137 7.3385 4.93972 9.37763 2.98902 9.9036C2.46712 10.0443 2.20617 10.1147 2.10308 10.2492\
                 C2 10.3838 2 10.6003 2 11.0332V12.9669C2 13.3998 2 13.6163 2.10308 13.7508\
                 C2.20615 13.8854 2.46711 13.9558 2.98902 14.0965C4.9394 14.6225 6.16008 16.6616 5.65672 18.5992\
                 C5.51829 19.1321 5.44907 19.3985 5.51516 19.5548C5.58126 19.7111 5.77092 19.8188 6.15025 20.0341\
                 L7.87495 21.0134C8.24721 21.2247 8.43334 21.3304 8.6004 21.3079C8.76746 21.2854 8.95588 21.0973 9.33271 20.7213\
                 C10.7927 19.2644 13.2088 19.2643 14.6689 20.7212C15.0457 21.0973 15.2341 21.2853 15.4012 21.3078\
                 C15.5682 21.3303 15.7544 21.2246 16.1266 21.0133L17.8513 20.034C18.2307 19.8187 18.4204 19.711 18.4864 19.5547\
                 C18.5525 19.3984 18.4833 19.132 18.3448 18.5991C17.8412 16.6616 19.0609 14.6226 21.011 14.0965Z"
            }
            // Body, head, a seam, antennae and three legs a side.
            Icon::Bug => {
                "M12 20.5C9.24 20.5 7 18.26 7 15.5V12C7 10.07 8.57 8.5 10.5 8.5H13.5C15.43 8.5 17 10.07 17 12V15.5\
                 C17 18.26 14.76 20.5 12 20.5Z M9.5 8.5V8C9.5 6.62 10.62 5.5 12 5.5C13.38 5.5 14.5 6.62 14.5 8V8.5\
                 M12 12V20.5 M10.4 5.9L8.8 3.5 M13.6 5.9L15.2 3.5\
                 M7 11.5L4 9.5 M7 15H3.5 M7.5 18.5L4.5 20.5 M17 11.5L20 9.5 M17 15H20.5 M16.5 18.5L19.5 20.5"
            }
            // Drawn for Reverie in its Figma file (16 x 16), scaled to the 24 grid.
            Icon::Pause => {
                "M8.25 4.5C9.3105 4.5 9.8409 4.4999 10.1704 4.9116C10.4999 5.3235 10.5 5.9867 10.5 7.3125\
                 V16.6875C10.5 18.0134 10.4999 18.6765 10.1704 19.0884C9.8409 19.5 9.3105 19.5 8.25 19.5\
                 C7.1895 19.5 6.6591 19.5 6.3296 19.0884C6.0001 18.6765 6 18.0134 6 16.6875V7.3125\
                 C6 5.9867 6.0001 5.3235 6.3296 4.9116C6.6591 4.4999 7.1895 4.5 8.25 4.5ZM15.75 4.5\
                 C16.8105 4.5 17.3409 4.5 17.6705 4.9116C17.9999 5.3235 18 5.9867 18 7.3125V16.6875\
                 C18 18.0134 17.9999 18.6765 17.6705 19.0884C17.3409 19.5 16.8105 19.5 15.75 19.5\
                 C14.6895 19.5 14.1591 19.5 13.8296 19.0884C13.5001 18.6765 13.5 18.0134 13.5 16.6875V7.3125\
                 C13.5 5.9867 13.5001 5.3235 13.8296 4.9116C14.1592 4.5 14.6895 4.5 15.75 4.5Z"
            }
            Icon::Play => {
                "M18.8906 12.846C18.5371 14.189 16.8667 15.138 13.5257 17.0361C10.296 18.8709 8.6812 19.7884 7.37983 19.4196\
                 C6.8418 19.2671 6.35159 18.9776 5.95624 18.5787C5 17.6139 5 15.7426 5 12C5 8.2574 5 6.3861 5.95624 5.42132\
                 C6.35159 5.02245 6.8418 4.73288 7.37983 4.58042C8.6812 4.21165 10.296 5.12907 13.5257 6.96393\
                 C16.8667 8.86197 18.5371 9.811 18.8906 11.154C19.0365 11.7084 19.0365 12.2916 18.8906 12.846Z"
            }
            // The next two are 16 x 16 in the Figma file, scaled to the 24 grid.
            // Their holes rely on the even-odd fill (Direct2D's default).
            Icon::Info => {
                "M12 10.9995C12.5519 10.9998 12.9988 11.4481 12.999 12V15.999C12.999 16.5511 12.5521 16.9992 12 16.9995\
                 C11.4479 16.9992 10.9995 16.5511 10.9995 15.999V12C10.9998 11.4481 11.4481 10.9998 12 10.9995Z\
                 M12.1274 7.0063C12.7576 7.0704 13.2493 7.6031 13.2495 8.25C13.2492 8.9399 12.6901 9.4992 12 9.4995\
                 C11.353 9.4993 10.8204 9.0075 10.7563 8.3774L10.749 8.25L10.7563 8.1211C10.8208 7.4915 11.3533 6.9993 12 6.999\
                 L12.1274 7.0063Z M12 0.999C18.0747 0.9993 22.9992 5.9252 22.9995 12C22.9992 18.0747 18.0747 22.9992 12 22.9995\
                 C5.9253 22.9992 0.9993 18.0747 0.999 12C0.9993 5.9253 5.9253 0.9993 12 0.999ZM12 3\
                 C7.0298 3.0003 3.0003 7.0298 3 12C3.0003 16.9701 7.0298 20.9997 12 21C16.9701 20.9997 20.9997 16.9701 21 12\
                 C20.9997 7.0298 16.9701 3.0003 12 3Z"
            }
            Icon::Gameboy => {
                "M12 1.9995C15.7496 1.9995 17.6247 1.9998 18.939 2.9546C19.3635 3.263 19.7366 3.6375 20.045 4.062\
                 C20.9995 5.3763 21 7.2516 21 11.001V13.0005C21 16.7501 20.9999 18.6252 20.045 19.9395\
                 C19.7366 20.3638 19.3633 20.737 18.939 21.0455C17.6247 22.0004 15.7497 22.0005 12 22.0005\
                 C8.2503 22.0005 6.3754 22.0004 5.061 21.0455C4.6367 20.737 4.2634 20.3638 3.9551 19.9395\
                 C3.0002 18.6252 3 16.7501 3 13.0005V11.001C3 7.2516 3.0004 5.3763 3.9551 4.062\
                 C4.2635 3.6375 4.6366 3.263 5.061 2.9546C6.3754 1.9999 8.2505 1.9995 12 1.9995Z\
                 M9 14.25C8.586 14.2503 8.25 14.586 8.25 15V16.2495H7.0005C6.5864 16.2495 6.2508 16.5855 6.2505 16.9995\
                 C6.2505 17.4137 6.5863 17.7495 7.0005 17.7495H8.25V19.0005C8.2503 19.4143 8.5862 19.7502 9 19.7505\
                 C9.4138 19.7502 9.7497 19.4143 9.75 19.0005V17.7495H11.001C11.4148 17.7491 11.751 17.4134 11.751 16.9995\
                 C11.7507 16.5858 11.4146 16.2499 11.001 16.2495H9.75V15C9.75 14.5859 9.414 14.2502 9 14.25Z\
                 M16.9995 15.2505C16.5855 15.2508 16.2495 15.5865 16.2495 16.0005V18C16.2499 18.4137 16.5858 18.7497 16.9995 18.75\
                 C17.4135 18.75 17.7491 18.4139 17.7495 18V16.0005C17.7495 15.5863 17.4137 15.2505 16.9995 15.2505Z\
                 M9.4995 6C8.7233 6 8.335 6.0006 8.0288 6.1274C7.6207 6.2966 7.2956 6.6202 7.1265 7.0283\
                 C6.9996 7.3346 7.0005 7.7239 7.0005 8.5005C7.0005 9.2766 6.9997 9.665 7.1265 9.9712\
                 C7.2956 10.3796 7.6204 10.7044 8.0288 10.8735C8.335 11.0004 8.7234 10.9995 9.4995 10.9995H14.5005\
                 C15.2767 10.9995 15.6651 11.0004 15.9713 10.8735C16.3796 10.7044 16.7045 10.3796 16.8735 9.9712\
                 C17.0004 9.665 16.9995 9.2766 16.9995 8.5005C16.9995 7.7239 17.0004 7.3346 16.8735 7.0283\
                 C16.7045 6.6202 16.3794 6.2966 15.9713 6.1274C15.6651 6.0006 15.2767 6 14.5005 6H9.4995Z"
            }
            Icon::Speaker => {
                "M14 14.8135V9.18646C14 6.04126 14 4.46866 13.0747 4.0773C12.1494 3.68593 11.0603 4.79793 8.88232 7.02192\
                 C7.75439 8.17365 7.11085 8.42869 5.50604 8.42869C4.10257 8.42869 3.40084 8.42869 2.89675 8.77262\
                 C1.85035 9.48655 2.00852 10.882 2.00852 12C2.00852 13.118 1.85035 14.5134 2.89675 15.2274\
                 C3.40084 15.5713 4.10257 15.5713 5.50604 15.5713C7.11085 15.5713 7.75439 15.8264 8.88232 16.9781\
                 C11.0603 19.2021 12.1494 20.3141 13.0747 19.9227C14 19.5313 14 17.9587 14 14.8135Z \
                 M17 9C17.6254 9.81968 18 10.8634 18 12C18 13.1366 17.6254 14.1803 17 15 \
                 M20 7C21.2508 8.36613 22 10.1057 22 12C22 13.8943 21.2508 15.6339 20 17"
            }
            Icon::SpeakerMuted => {
                "M14 14.8135V9.18646C14 6.04126 14 4.46866 13.0747 4.0773C12.1494 3.68593 11.0603 4.79793 8.88232 7.02192\
                 C7.75439 8.17365 7.11085 8.42869 5.50604 8.42869C4.10257 8.42869 3.40084 8.42869 2.89675 8.77262\
                 C1.85035 9.48655 2.00852 10.882 2.00852 12C2.00852 13.118 1.85035 14.5134 2.89675 15.2274\
                 C3.40084 15.5713 4.10257 15.5713 5.50604 15.5713C7.11085 15.5713 7.75439 15.8264 8.88232 16.9781\
                 C11.0603 19.2021 12.1494 20.3141 13.0747 19.9227C14 19.5313 14 17.9587 14 14.8135Z \
                 M18 10L22 14M18 14L22 10"
            }
            Icon::Download => {
                "M3 17C3 17.93 3 18.395 3.1022 18.7765C3.3796 19.8117 4.1883 20.6204 5.2235 20.8978C5.605 21 6.07 21 7 21H17\
                 C17.93 21 18.395 21 18.7765 20.8978C19.8117 20.6204 20.6204 19.8117 20.8978 18.7765C21 18.395 21 17.93 21 17 \
                 M16.5 11.5C16.5 11.5 13.1858 16 12 16C10.8142 16 7.5 11.5 7.5 11.5 M12 15V3"
            }
            // Exported from the design as is: one path each, holes by even-odd.
            Icon::Logo => {
                "M75.8145 46.1585C81.7667 43.7767 86.602 40.677 89.9334 37.1075C93.2649 33.5381 95 29.5978 95 25.6022\
                 C95 18.812 89.9956 12.3 81.0876 7.4987C72.1796 2.69736 60.0978 0 47.5 0\
                 C34.9022 0 22.8204 2.69736 13.9124 7.4987C5.00445 12.3 0 18.812 0 25.6022\
                 C-4.22672e-06 29.5978 1.73513 33.5381 5.06658 37.1075C8.39802 40.677 13.2333 43.7767 19.1855 46.1585\
                 C19.3502 46.2244 19.5285 46.2489 19.7049 46.2297C19.8812 46.2106 20.0502 46.1485 20.1971 46.0488\
                 C20.3439 45.9491 20.4642 45.8149 20.5473 45.6579C20.6304 45.5009 20.6738 45.3258 20.6738 45.1481\
                 V28.1712C20.6738 28.0725 20.647 27.9757 20.5963 27.8911\
                 C20.5456 27.8065 20.4729 27.7373 20.3859 27.6909C16.7885 25.7737 14.6388 23.5122 14.1737 21.1556\
                 C13.7086 18.7991 14.9462 16.4389 17.75 14.3353C20.5539 12.2316 24.8152 10.4661 30.0645 9.23319\
                 C35.3137 8.0003 41.3471 7.34792 47.5 7.34792C53.6529 7.34792 59.6863 8.0003 64.9355 9.23319\
                 C70.1848 10.4661 74.4461 12.2316 77.25 14.3353C80.0538 16.4389 81.2914 18.7991 80.8263 21.1556\
                 C80.3612 23.5122 78.2115 25.7737 74.6141 27.6909C74.5271 27.7373 74.4544 27.8065 74.4037 27.8911\
                 C74.353 27.9757 74.3262 28.0725 74.3262 28.1712V45.1481\
                 C74.3262 45.3258 74.3696 45.5009 74.4527 45.6579C74.5359 45.8149 74.6561 45.9491 74.8029 46.0488\
                 C74.9498 46.1485 75.1188 46.2106 75.2951 46.2297C75.4715 46.2489 75.6498 46.2244 75.8145 46.1585Z\
                 M60.7186 32.8929V48.9121C60.7186 49.0706 60.7531 49.2272 60.8198 49.3709\
                 C60.8865 49.5146 60.9838 49.642 61.1048 49.7441C61.2257 49.8462 61.3675 49.9206 61.5202 49.9621\
                 C61.6728 50.0036 61.8327 50.0111 61.9886 49.9842C64.9326 49.476 67.7775 48.8141 70.4828 48.0079\
                 C70.7071 47.9411 70.9038 47.8035 71.0436 47.6156C71.1835 47.4277 71.259 47.1996 71.259 46.9652\
                 V30.769C71.259 30.5957 71.2177 30.425 71.1386 30.271C71.0594 30.1169 70.9447 29.9841 70.8039 29.8835\
                 C70.6632 29.7828 70.5005 29.7173 70.3294 29.6924C70.1583 29.6675 69.9837 29.6839 69.8202 29.7403\
                 C67.3668 30.5858 64.6012 31.2872 61.6134 31.8218C61.3625 31.8667 61.1354 31.9986 60.9718 32.1945\
                 C60.8082 32.3903 60.7186 32.6375 60.7186 32.8929ZM34.2814 32.8929V48.9121\
                 C34.2814 49.0706 34.2469 49.2272 34.1802 49.3709C34.1135 49.5146 34.0162 49.642 33.8952 49.7441\
                 C33.7743 49.8462 33.6325 49.9206 33.4798 49.9621C33.3272 50.0036 33.1673 50.0111 33.0114 49.9842\
                 C30.0674 49.476 27.2225 48.8141 24.5171 48.0079C24.2929 47.9411 24.0962 47.8035 23.9564 47.6156\
                 C23.8165 47.4277 23.741 47.1996 23.741 46.9652V30.769C23.741 30.5957 23.7823 30.425 23.8614 30.271\
                 C23.9406 30.1169 24.0553 29.9841 24.1961 29.8835C24.3368 29.7828 24.4995 29.7173 24.6706 29.6924\
                 C24.8417 29.6675 25.0163 29.6839 25.1798 29.7403C27.6332 30.5858 30.3987 31.2872 33.3866 31.8218\
                 C33.6375 31.8667 33.8646 31.9986 34.0282 32.1945C34.1918 32.3903 34.2814 32.6375 34.2814 32.8929Z"
            }
            Icon::Wordmark => {
                "M-4.07696e-05 0.827808H22.176C25.032 0.851807 27.66 1.31981 30.06 2.2318\
                 C32.46 3.11981 34.38 4.58381 35.82 6.62381C37.284 8.63981 38.016 11.3278 38.016 14.6878\
                 C38.016 17.5198 37.464 19.8838 36.36 21.7798C35.28 23.6518 33.792 25.1158 31.896 26.1718\
                 C30.024 27.2278 27.9 27.9358 25.524 28.2958L37.872 50.4718H28.548L16.56 28.6198H8.35196V50.4718\
                 H-4.07696e-05V0.827808ZM8.35196 22.3558H20.052C21.708 22.3558 23.256 21.9958 24.696 21.2758\
                 C26.16 20.5558 27.336 19.6078 28.224 18.4318C29.136 17.2558 29.58 15.9838 29.556 14.6158\
                 C29.58 13.4158 29.196 12.2638 28.404 11.1598C27.636 10.0558 26.58 9.15581 25.236 8.45981\
                 C23.892 7.73981 22.392 7.3798 20.736 7.3798H8.35196V22.3558ZM43.9998 31.8238\
                 C44.0478 25.8478 45.7038 21.1078 48.9678 17.6038C52.2318 14.0998 56.7198 12.3478 62.4318 12.3478\
                 C66.3198 12.3478 69.5958 13.1878 72.2598 14.8678C74.9238 16.5238 76.9398 18.8038 78.3078 21.7078\
                 C79.6758 24.5878 80.3598 27.8758 80.3598 31.5718V33.1198H52.5678\
                 C52.6878 35.1118 53.2278 37.0198 54.1878 38.8438C55.1718 40.6438 56.4078 42.1078 57.8958 43.2358\
                 C59.4078 44.3638 61.0158 44.9158 62.7198 44.8918C64.0158 44.8918 65.3118 44.6638 66.6078 44.2078\
                 C67.9278 43.7278 69.0318 43.1038 69.9198 42.3358C70.8078 41.5438 71.2638 40.6918 71.2878 39.7798\
                 L79.5318 39.6358C79.3158 42.2758 78.3678 44.4598 76.6878 46.1878\
                 C75.0078 47.9158 72.9078 49.2118 70.3878 50.0758C67.8918 50.9158 65.2998 51.3358 62.6118 51.3358\
                 C58.7718 51.3358 55.4598 50.4958 52.6758 48.8158C49.8918 47.1118 47.7438 44.7958 46.2318 41.8678\
                 C44.7438 38.9158 43.9998 35.5678 43.9998 31.8238ZM71.8278 27.6118\
                 C71.6598 24.9718 70.7838 22.7758 69.1998 21.0238C67.6158 19.2718 65.3598 18.3958 62.4318 18.3958\
                 C60.5118 18.3958 58.8438 18.8398 57.4278 19.7278C56.0118 20.6158 54.8838 21.7678 54.0438 23.1838\
                 C53.2278 24.5758 52.7238 26.0518 52.5318 27.6118H71.8278ZM86.5237 13.2118H95.1637L105.352 42.5878\
                 L115.54 13.2118H124.18L110.428 50.4718H100.24L86.5237 13.2118ZM130.344 31.8238\
                 C130.392 25.8478 132.048 21.1078 135.312 17.6038C138.576 14.0998 143.064 12.3478 148.776 12.3478\
                 C152.664 12.3478 155.94 13.1878 158.604 14.8678C161.268 16.5238 163.284 18.8038 164.652 21.7078\
                 C166.02 24.5878 166.704 27.8758 166.704 31.5718V33.1198H138.912\
                 C139.032 35.1118 139.572 37.0198 140.532 38.8438C141.516 40.6438 142.752 42.1078 144.24 43.2358\
                 C145.752 44.3638 147.36 44.9158 149.064 44.8918C150.36 44.8918 151.656 44.6638 152.952 44.2078\
                 C154.272 43.7278 155.376 43.1038 156.264 42.3358C157.152 41.5438 157.608 40.6918 157.632 39.7798\
                 L165.876 39.6358C165.66 42.2758 164.712 44.4598 163.032 46.1878\
                 C161.352 47.9158 159.252 49.2118 156.732 50.0758C154.236 50.9158 151.644 51.3358 148.956 51.3358\
                 C145.116 51.3358 141.804 50.4958 139.02 48.8158C136.236 47.1118 134.088 44.7958 132.576 41.8678\
                 C131.088 38.9158 130.344 35.5678 130.344 31.8238ZM158.172 27.6118\
                 C158.004 24.9718 157.128 22.7758 155.544 21.0238C153.96 19.2718 151.704 18.3958 148.776 18.3958\
                 C146.856 18.3958 145.188 18.8398 143.772 19.7278C142.356 20.6158 141.228 21.7678 140.388 23.1838\
                 C139.572 24.5758 139.068 26.0518 138.876 27.6118H158.172ZM183.271 13.2118H190.867L191.191 22.4998\
                 L191.155 23.2198C191.659 20.3158 192.799 18.0478 194.575 16.4158\
                 C196.351 14.7598 199.171 13.6918 203.035 13.2118L206.815 12.8878V19.9798H203.611\
                 C201.259 20.2438 199.171 20.9638 197.347 22.1398C195.523 23.3158 194.083 24.7558 193.027 26.4598\
                 C191.995 28.1398 191.479 29.8798 191.479 31.6798V43.5598H198.607V50.4718H177.007V43.5598H183.271\
                 V13.2118ZM221.907 19.0798V13.2118H240.771V43.5598H249.123V50.4718H220.611V43.5598H232.419V19.0798\
                 H221.907ZM232.311 -0.000192642H240.879V7.05581H232.311V-0.000192642ZM259.859 31.8238\
                 C259.907 25.8478 261.563 21.1078 264.827 17.6038C268.091 14.0998 272.579 12.3478 278.291 12.3478\
                 C282.179 12.3478 285.455 13.1878 288.119 14.8678C290.783 16.5238 292.799 18.8038 294.167 21.7078\
                 C295.535 24.5878 296.219 27.8758 296.219 31.5718V33.1198H268.427\
                 C268.547 35.1118 269.087 37.0198 270.047 38.8438C271.031 40.6438 272.267 42.1078 273.755 43.2358\
                 C275.267 44.3638 276.875 44.9158 278.579 44.8918C279.875 44.8918 281.171 44.6638 282.467 44.2078\
                 C283.787 43.7278 284.891 43.1038 285.779 42.3358C286.667 41.5438 287.123 40.6918 287.147 39.7798\
                 L295.391 39.6358C295.175 42.2758 294.227 44.4598 292.547 46.1878\
                 C290.867 47.9158 288.767 49.2118 286.247 50.0758C283.751 50.9158 281.159 51.3358 278.471 51.3358\
                 C274.631 51.3358 271.319 50.4958 268.535 48.8158C265.751 47.1118 263.603 44.7958 262.091 41.8678\
                 C260.603 38.9158 259.859 35.5678 259.859 31.8238ZM287.687 27.6118\
                 C287.519 24.9718 286.643 22.7758 285.059 21.0238C283.475 19.2718 281.219 18.3958 278.291 18.3958\
                 C276.371 18.3958 274.703 18.8398 273.287 19.7278C271.871 20.6158 270.743 21.7678 269.903 23.1838\
                 C269.087 24.5758 268.583 26.0518 268.391 27.6118H287.687Z"
            }
        }
    }

    /// Filled instead of stroked: solid shapes like Clipster's play and
    /// pause buttons.
    pub fn filled(self) -> bool {
        matches!(self, Icon::Pause | Icon::Play | Icon::Info | Icon::Gameboy | Icon::Logo | Icon::Wordmark)
    }

    /// The parsed path. The paths above are known to parse (see the tests).
    pub fn segments(self) -> Vec<Seg> {
        parse(self.path()).unwrap_or_default()
    }
}

/// One step of a path, in absolute coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    /// Starts a new open figure.
    Move(f32, f32),
    Line(f32, f32),
    /// Two control points, then the end point.
    Cubic([f32; 2], [f32; 2], [f32; 2]),
    /// One control point, then the end point.
    Quad([f32; 2], [f32; 2]),
    /// Closes the current figure.
    Close,
}

/// Parses SVG path data: M L H V C S Q T Z, absolute and relative. Arcs
/// aren't supported (no icon here uses them); they're an error, so a new
/// icon that needs them fails its test instead of drawing wrong.
pub fn parse(d: &str) -> Result<Vec<Seg>, String> {
    let mut nums = Tokens { s: d.as_bytes(), i: 0 };
    let mut out = Vec::new();
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let (mut start_x, mut start_y) = (0.0f32, 0.0f32);
    // The previous cubic's second control point and quad's control point,
    // for S and T, which reflect them.
    let mut last_cubic: Option<[f32; 2]> = None;
    let mut last_quad: Option<[f32; 2]> = None;
    let mut cmd = None;
    loop {
        let c = match nums.command() {
            Some(c) => c,
            None if nums.at_end() => break,
            // Numbers without a letter repeat the last command (a move
            // repeats as a line).
            None => match cmd {
                Some(b'M') => b'L',
                Some(b'm') => b'l',
                Some(c) => c,
                None => return Err(format!("path data starts without a command: {d:?}")),
            },
        };
        cmd = Some(c);
        let rel = c.is_ascii_lowercase();
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
        let point = |nums: &mut Tokens| -> Result<[f32; 2], String> { Ok([ox + nums.number()?, oy + nums.number()?]) };
        let (mut cubic, mut quad) = (None, None);
        match c.to_ascii_uppercase() {
            b'M' => {
                let [px, py] = point(&mut nums)?;
                (x, y, start_x, start_y) = (px, py, px, py);
                out.push(Seg::Move(x, y));
            }
            b'L' => {
                [x, y] = point(&mut nums)?;
                out.push(Seg::Line(x, y));
            }
            b'H' => {
                x = ox + nums.number()?;
                out.push(Seg::Line(x, y));
            }
            b'V' => {
                y = oy + nums.number()?;
                out.push(Seg::Line(x, y));
            }
            b'C' | b'S' => {
                let c1 = if c.eq_ignore_ascii_case(&b'C') {
                    point(&mut nums)?
                } else {
                    last_cubic.map_or([x, y], |[cx, cy]| [2.0 * x - cx, 2.0 * y - cy])
                };
                let (c2, p) = (point(&mut nums)?, point(&mut nums)?);
                out.push(Seg::Cubic(c1, c2, p));
                [x, y] = p;
                cubic = Some(c2);
            }
            b'Q' | b'T' => {
                let c1 = if c.eq_ignore_ascii_case(&b'Q') {
                    point(&mut nums)?
                } else {
                    last_quad.map_or([x, y], |[cx, cy]| [2.0 * x - cx, 2.0 * y - cy])
                };
                let p = point(&mut nums)?;
                out.push(Seg::Quad(c1, p));
                [x, y] = p;
                quad = Some(c1);
            }
            b'Z' => {
                out.push(Seg::Close);
                (x, y) = (start_x, start_y);
            }
            _ => return Err(format!("unsupported path command {:?}", c as char)),
        }
        (last_cubic, last_quad) = (cubic, quad);
    }
    Ok(out)
}

struct Tokens<'a> {
    s: &'a [u8],
    i: usize,
}

impl Tokens<'_> {
    fn skip_separators(&mut self) {
        while self.i < self.s.len() && (self.s[self.i].is_ascii_whitespace() || self.s[self.i] == b',') {
            self.i += 1;
        }
    }

    fn at_end(&mut self) -> bool {
        self.skip_separators();
        self.i >= self.s.len()
    }

    /// The next command letter, if the next token is one.
    fn command(&mut self) -> Option<u8> {
        self.skip_separators();
        let c = *self.s.get(self.i)?;
        (c.is_ascii_alphabetic() && c != b'e' && c != b'E').then(|| {
            self.i += 1;
            c
        })
    }

    /// The next number: an optional sign, digits with at most one point,
    /// and an optional exponent. "1.5.5" is two numbers, as in SVG.
    fn number(&mut self) -> Result<f32, String> {
        self.skip_separators();
        let start = self.i;
        let at = |i: usize| self.s.get(i).copied();
        let mut i = self.i;
        if matches!(at(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let mut point = false;
        while let Some(c) = at(i) {
            if c.is_ascii_digit() {
                i += 1;
            } else if c == b'.' && !point {
                point = true;
                i += 1;
            } else {
                break;
            }
        }
        if matches!(at(i), Some(b'e' | b'E')) {
            let mut j = i + 1;
            if matches!(at(j), Some(b'+' | b'-')) {
                j += 1;
            }
            if at(j).is_some_and(|c| c.is_ascii_digit()) {
                while at(j).is_some_and(|c| c.is_ascii_digit()) {
                    j += 1;
                }
                i = j;
            }
        }
        let text = std::str::from_utf8(&self.s[start..i]).unwrap_or("");
        let n = text.parse::<f32>().map_err(|_| format!("expected a number at byte {start}"))?;
        self.i = i;
        Ok(n)
    }
}

/// Fills a filled icon's path at `size` x `size` pixels: one coverage value
/// per pixel (0 to 255, row by row from the top), with the even-odd rule
/// Direct2D uses for these paths. 4 x 4 samples per pixel smooth the edges.
/// The path's box (`view_box`, width and height) is scaled to fit the
/// square and centred in it: a wide box fills the width, with space above
/// and below. For images that aren't drawn by Direct2D, like the tray icon.
pub fn coverage(segs: &[Seg], view_box: [f32; 2], size: usize) -> Vec<u8> {
    const SAMPLES: usize = 4;
    let edges = flatten(segs);
    let [w, h] = view_box;
    // Pixels per path unit, and where the box's corner lands.
    let k = size as f32 / w.max(h);
    let (ox, oy) = ((size as f32 - w * k) / 2.0, (size as f32 - h * k) / 2.0);
    let mut out = vec![0u8; size * size];
    let mut hits = vec![0u16; size];
    let mut xs: Vec<f32> = Vec::new();
    for row in 0..size {
        hits.fill(0);
        for sub in 0..SAMPLES {
            // The sample row's height, in the icon's box.
            let y = (row as f32 + (sub as f32 + 0.5) / SAMPLES as f32 - oy) / k;
            xs.clear();
            for &([x0, y0], [x1, y1]) in &edges {
                if (y0 <= y) != (y1 <= y) {
                    xs.push(x0 + (y - y0) / (y1 - y0) * (x1 - x0));
                }
            }
            xs.sort_by(f32::total_cmp);
            for span in xs.as_chunks::<2>().0 {
                // Sample columns whose centres fall inside the span.
                let first = ((span[0] * k + ox) * SAMPLES as f32 - 0.5).ceil().max(0.0) as usize;
                let end = (((span[1] * k + ox) * SAMPLES as f32 - 0.5).floor() + 1.0).clamp(0.0, (size * SAMPLES) as f32) as usize;
                for col in first..end {
                    hits[col / SAMPLES] += 1;
                }
            }
        }
        for (px, &n) in out[row * size..][..size].iter_mut().zip(&hits) {
            *px = (n as u32 * 255 / (SAMPLES * SAMPLES) as u32) as u8;
        }
    }
    out
}

/// The path as straight edges, every figure closed (as a fill closes it).
fn flatten(segs: &[Seg]) -> Vec<([f32; 2], [f32; 2])> {
    const STEPS: usize = 16;
    let mut edges = Vec::new();
    let (mut start, mut at) = ([0.0f32; 2], [0.0f32; 2]);
    let close = |edges: &mut Vec<_>, at: [f32; 2], start: [f32; 2]| {
        if at != start {
            edges.push((at, start));
        }
    };
    for seg in segs {
        match *seg {
            Seg::Move(x, y) => {
                close(&mut edges, at, start);
                start = [x, y];
                at = start;
            }
            Seg::Line(x, y) => {
                edges.push((at, [x, y]));
                at = [x, y];
            }
            Seg::Cubic(c1, c2, end) => {
                let p0 = at;
                for i in 1..=STEPS {
                    let t = i as f32 / STEPS as f32;
                    let u = 1.0 - t;
                    let point = |k: usize| {
                        u * u * u * p0[k] + 3.0 * u * u * t * c1[k] + 3.0 * u * t * t * c2[k] + t * t * t * end[k]
                    };
                    let next = [point(0), point(1)];
                    edges.push((at, next));
                    at = next;
                }
            }
            Seg::Quad(c, end) => {
                let p0 = at;
                for i in 1..=STEPS {
                    let t = i as f32 / STEPS as f32;
                    let u = 1.0 - t;
                    let point = |k: usize| u * u * p0[k] + 2.0 * u * t * c[k] + t * t * end[k];
                    let next = [point(0), point(1)];
                    edges.push((at, next));
                    at = next;
                }
            }
            Seg::Close => {
                close(&mut edges, at, start);
                at = start;
            }
        }
    }
    close(&mut edges, at, start);
    edges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_parses_and_stays_in_its_box() {
        for (i, icon) in Icon::ALL.into_iter().enumerate() {
            // The renderer finds an icon's geometry at `icon as usize`.
            assert_eq!(icon as usize, i, "{icon:?} is out of order in ALL");
            let segs = parse(icon.path()).unwrap_or_else(|e| panic!("{icon:?}: {e}"));
            assert!(matches!(segs.first(), Some(Seg::Move(..))), "{icon:?} starts with a move");
            let points = segs.iter().flat_map(|s| match *s {
                Seg::Move(x, y) | Seg::Line(x, y) => vec![[x, y]],
                Seg::Cubic(a, b, c) => vec![a, b, c],
                Seg::Quad(a, b) => vec![a, b],
                Seg::Close => vec![],
            });
            // The design's export leaves a few points, control points mostly, a
            // hair outside the box.
            let [w, h] = icon.view_box();
            for [x, y] in points {
                assert!((-0.05..=w + 0.05).contains(&x) && (-0.05..=h + 0.05).contains(&y), "{icon:?} point {x},{y}");
            }
        }
    }

    #[test]
    fn commands_absolute_relative_and_implicit() {
        let segs = parse("M1 2 3 4h1v-1l1,1Z m1-1 c1 0 1 1 1 1 s0 1 1 1").unwrap();
        assert_eq!(
            segs,
            vec![
                Seg::Move(1.0, 2.0),
                Seg::Line(3.0, 4.0),
                Seg::Line(4.0, 4.0),
                Seg::Line(4.0, 3.0),
                Seg::Line(5.0, 4.0),
                Seg::Close,
                Seg::Move(2.0, 1.0),
                Seg::Cubic([3.0, 1.0], [3.0, 2.0], [3.0, 2.0]),
                // S reflects the previous second control point (3, 2)
                // about the current point (3, 2).
                Seg::Cubic([3.0, 2.0], [3.0, 3.0], [4.0, 3.0]),
            ]
        );
    }

    #[test]
    fn numbers_run_together_as_in_svg() {
        let segs = parse("M.5.5L-1.5-2e1").unwrap();
        assert_eq!(segs, vec![Seg::Move(0.5, 0.5), Seg::Line(-1.5, -20.0)]);
    }

    #[test]
    fn arcs_and_garbage_are_errors() {
        assert!(parse("M0 0A1 1 0 0 1 2 2").is_err());
        assert!(parse("M0").is_err());
        assert!(parse("1 2").is_err());
    }

    #[test]
    fn coverage_fills_inside_and_smooths_edges() {
        // A square from 6 to 18: the middle half of a 24-pixel image.
        let square = parse("M6 6H18V18H6Z").unwrap();
        let px = coverage(&square, [24.0, 24.0], 24);
        assert_eq!(px[12 * 24 + 12], 255);
        assert_eq!(px[2 * 24 + 2], 0);
        assert_eq!(px.iter().filter(|&&a| a == 255).count(), 12 * 12);
        // Half a pixel in from each side at 48 pixels: an edge straddling
        // pixels comes out half covered.
        let half = parse("M6.25 6.25H17.75V17.75H6.25Z").unwrap();
        let px = coverage(&half, [24.0, 24.0], 48);
        assert_eq!(px[24 * 48 + 12], 127);
        // Even-odd: a hole stays empty.
        let ring = parse("M2 2H22V22H2Z M8 8H16V16H8Z").unwrap();
        let px = coverage(&ring, [24.0, 24.0], 24);
        assert_eq!(px[12 * 24 + 12], 0);
        assert_eq!(px[4 * 24 + 4], 255);
    }

    #[test]
    fn a_wide_box_fills_the_width_and_is_centred() {
        // A 48 x 24 box filled solid, in 16 pixels: 16 wide, 8 tall, rows
        // 4 to 11.
        let full = parse("M0 0H48V24H0Z").unwrap();
        let px = coverage(&full, [48.0, 24.0], 16);
        for row in 0..16 {
            let want = if (4..12).contains(&row) { 255 } else { 0 };
            assert!(px[row * 16..][..16].iter().all(|&a| a == want), "row {row}");
        }
    }

    #[test]
    fn the_logo_rasterizes() {
        let [w, h] = Icon::Logo.view_box();
        for size in [16, 20, 24, 32, 48, 256] {
            let px = coverage(&Icon::Logo.segments(), [w, h], size);
            let covered: u32 = px.iter().map(|&a| a as u32).sum::<u32>() / 255;
            let share = covered as f32 / (size * size) as f32;
            // The arch and its three legs cover about a quarter of the
            // square (the mark is half as tall as it is wide).
            assert!((0.18..0.32).contains(&share), "{size}: {share}");
            // Full width: the arch's sides reach the first and last
            // columns. Centred: the rows above and below it are empty.
            let k = size as f32 / w;
            let top = ((size as f32 - h * k) / 2.0) as usize;
            let column = |x: usize| (0..size).map(|y| px[y * size + x] as u32).sum::<u32>();
            assert!(column(0) > 0 && column(size - 1) > 0, "{size}");
            assert!(px[..top * size].iter().all(|&a| a == 0), "{size}: above");
            assert!(px[(size - top) * size..].iter().all(|&a| a == 0), "{size}: below");
            if size >= 32 {
                // The arch's band at the top middle; the hollow under it.
                let at = |x: f32, y: f32| px[((size as f32 - h * k) / 2.0 + y * k) as usize * size + (x * k) as usize];
                assert!(at(47.5, 3.6) > 200, "{size}");
                assert!(at(47.5, 20.0) < 60, "{size}");
            }
        }
    }
}
