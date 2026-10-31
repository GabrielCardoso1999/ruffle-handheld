use sdl2::keyboard::Keycode;
use sdl2::controller::{Button, Axis};
use ruffle_core::events::{KeyDescriptor, KeyLocation, LogicalKey, NamedKey, PhysicalKey};
use std::time::Instant;

const DEAD_ZONE: f32 = 0.15; // 摇杆径向死区（0.0 ～ 1.0）
const MAX_UPDATE_DELTA_SECONDS: f32 = 1.0 / 30.0;
const STOP_SPEED: f32 = 0.5;
const STICK_RELEASE_RESPONSE_MULTIPLIER: f32 = 2.5;

pub fn sdl2_keycode_to_ruffle_key_descriptor(key: Keycode) -> Option<KeyDescriptor> {
    // TODO: Maybe do something with `android.scan_code()`?
    let physical_key = match key {
        Keycode::Up => PhysicalKey::ArrowUp,
        Keycode::Down => PhysicalKey::ArrowDown,
        Keycode::Left => PhysicalKey::ArrowLeft,
        Keycode::Right => PhysicalKey::ArrowRight,
        Keycode::A => PhysicalKey::KeyA,
        Keycode::B => PhysicalKey::KeyB,
        Keycode::C => PhysicalKey::KeyC,
        Keycode::D => PhysicalKey::KeyD,
        Keycode::E => PhysicalKey::KeyE,
        Keycode::F => PhysicalKey::KeyF,
        Keycode::G => PhysicalKey::KeyG,
        Keycode::H => PhysicalKey::KeyH,
        Keycode::I => PhysicalKey::KeyI,
        Keycode::J => PhysicalKey::KeyJ,
        Keycode::K => PhysicalKey::KeyK,
        Keycode::L => PhysicalKey::KeyL,
        Keycode::M => PhysicalKey::KeyM,
        Keycode::N => PhysicalKey::KeyN,
        Keycode::O => PhysicalKey::KeyO,
        Keycode::P => PhysicalKey::KeyP,
        Keycode::Q => PhysicalKey::KeyQ,
        Keycode::R => PhysicalKey::KeyR,
        Keycode::S => PhysicalKey::KeyS,
        Keycode::T => PhysicalKey::KeyT,
        Keycode::U => PhysicalKey::KeyU,
        Keycode::V => PhysicalKey::KeyV,
        Keycode::W => PhysicalKey::KeyW,
        Keycode::X => PhysicalKey::KeyX,
        Keycode::Y => PhysicalKey::KeyY,
        Keycode::Z => PhysicalKey::KeyZ,
        Keycode::Num0 => PhysicalKey::Digit0,
        Keycode::Num1 => PhysicalKey::Digit1,
        Keycode::Num2 => PhysicalKey::Digit2,
        Keycode::Num3 => PhysicalKey::Digit3,
        Keycode::Num4 => PhysicalKey::Digit4,
        Keycode::Num5 => PhysicalKey::Digit5,
        Keycode::Num6 => PhysicalKey::Digit6,
        Keycode::Num7 => PhysicalKey::Digit7,
        Keycode::Num8 => PhysicalKey::Digit8,
        Keycode::Num9 => PhysicalKey::Digit9,
        Keycode::Space => PhysicalKey::Space,
        Keycode::LAlt => PhysicalKey::AltLeft,
        Keycode::LCtrl =>  PhysicalKey::ControlLeft,
        Keycode::Backspace => PhysicalKey::Backspace,

        _ => PhysicalKey::Unknown,
    };

    let logical_key = match key {
        Keycode::Up => LogicalKey::Named(NamedKey::ArrowUp),
        Keycode::Down => LogicalKey::Named(NamedKey::ArrowDown),
        Keycode::Left => LogicalKey::Named(NamedKey::ArrowLeft),
        Keycode::Right => LogicalKey::Named(NamedKey::ArrowRight),
        Keycode::Num0 => LogicalKey::Character('0'),
        Keycode::Num1 => LogicalKey::Character('1'),
        Keycode::Num2 => LogicalKey::Character('2'),
        Keycode::Num3 => LogicalKey::Character('3'),
        Keycode::Num4 => LogicalKey::Character('4'),
        Keycode::Num5 => LogicalKey::Character('5'),
        Keycode::Num6 => LogicalKey::Character('6'),
        Keycode::Num7 => LogicalKey::Character('7'),
        Keycode::Num8 => LogicalKey::Character('8'),
        Keycode::Num9 => LogicalKey::Character('9'),
        Keycode::A => LogicalKey::Character('a'),
        Keycode::B => LogicalKey::Character('b'),
        Keycode::C => LogicalKey::Character('c'),
        Keycode::D => LogicalKey::Character('d'),
        Keycode::E => LogicalKey::Character('e'),
        Keycode::F => LogicalKey::Character('f'),
        Keycode::G => LogicalKey::Character('g'),
        Keycode::H => LogicalKey::Character('h'),
        Keycode::I => LogicalKey::Character('i'),
        Keycode::J => LogicalKey::Character('j'),
        Keycode::K => LogicalKey::Character('k'),
        Keycode::L => LogicalKey::Character('l'),
        Keycode::M => LogicalKey::Character('m'),
        Keycode::N => LogicalKey::Character('n'),
        Keycode::O => LogicalKey::Character('o'),
        Keycode::P => LogicalKey::Character('p'),
        Keycode::Q => LogicalKey::Character('q'),
        Keycode::R => LogicalKey::Character('r'),
        Keycode::S => LogicalKey::Character('s'),
        Keycode::T => LogicalKey::Character('t'),
        Keycode::U => LogicalKey::Character('u'),
        Keycode::V => LogicalKey::Character('v'),
        Keycode::W => LogicalKey::Character('w'),
        Keycode::X => LogicalKey::Character('x'),
        Keycode::Y => LogicalKey::Character('y'),
        Keycode::Z => LogicalKey::Character('z'),
        Keycode::Comma => LogicalKey::Character(','),
        Keycode::Period => LogicalKey::Character('.'),
        Keycode::LAlt => LogicalKey::Named(NamedKey::Alt),
        Keycode::RAlt => LogicalKey::Named(NamedKey::Alt),
        Keycode::LShift => LogicalKey::Named(NamedKey::Shift),
        Keycode::RShift => LogicalKey::Named(NamedKey::Shift),
        Keycode::Tab => LogicalKey::Named(NamedKey::Tab),
        Keycode::Space => LogicalKey::Character(' '),
        Keycode::Return => LogicalKey::Named(NamedKey::Enter),
        Keycode::Backspace => LogicalKey::Named(NamedKey::Backspace),
        Keycode::Backquote => LogicalKey::Character('`'),
        Keycode::Minus => LogicalKey::Character('-'),
        Keycode::Equals => LogicalKey::Character('='),
        Keycode::LeftBracket => LogicalKey::Character('['),
        Keycode::RightBracket => LogicalKey::Character(']'),
        Keycode::Backslash => LogicalKey::Character('\\'),
        Keycode::Semicolon => LogicalKey::Character(';'),
        Keycode::Quote => LogicalKey::Character('\''),
        Keycode::Slash => LogicalKey::Character('/'),
        Keycode::Plus => LogicalKey::Character('+'),
        Keycode::PageUp => LogicalKey::Named(NamedKey::PageUp),
        Keycode::PageDown => LogicalKey::Named(NamedKey::PageDown),
        Keycode::Escape => LogicalKey::Named(NamedKey::Escape),
        Keycode::Delete => LogicalKey::Named(NamedKey::Delete),
        Keycode::LCtrl => LogicalKey::Named(NamedKey::Control),
        Keycode::RCtrl => LogicalKey::Named(NamedKey::Control),
        Keycode::CapsLock => LogicalKey::Named(NamedKey::CapsLock),
        Keycode::ScrollLock => LogicalKey::Named(NamedKey::ScrollLock),
        Keycode::Pause => LogicalKey::Named(NamedKey::Pause),
        Keycode::Home => LogicalKey::Named(NamedKey::Home),
        Keycode::End => LogicalKey::Named(NamedKey::End),
        Keycode::Insert => LogicalKey::Named(NamedKey::Insert),
        Keycode::F1 => LogicalKey::Named(NamedKey::F1),
        Keycode::F2 => LogicalKey::Named(NamedKey::F2),
        Keycode::F3 => LogicalKey::Named(NamedKey::F3),
        Keycode::F4 => LogicalKey::Named(NamedKey::F4),
        Keycode::F5 => LogicalKey::Named(NamedKey::F5),
        Keycode::F6 => LogicalKey::Named(NamedKey::F6),
        Keycode::F7 => LogicalKey::Named(NamedKey::F7),
        Keycode::F8 => LogicalKey::Named(NamedKey::F8),
        Keycode::F9 => LogicalKey::Named(NamedKey::F9),
        Keycode::F10 => LogicalKey::Named(NamedKey::F10),
        Keycode::F11 => LogicalKey::Named(NamedKey::F11),
        Keycode::F12 => LogicalKey::Named(NamedKey::F12),
        Keycode::NumLockClear => LogicalKey::Named(NamedKey::NumLock),
        Keycode::Kp0 => LogicalKey::Character('0'),
        Keycode::Kp1 => LogicalKey::Character('1'),
        Keycode::Kp2 => LogicalKey::Character('2'),
        Keycode::Kp3 => LogicalKey::Character('3'),
        Keycode::Kp4 => LogicalKey::Character('4'),
        Keycode::Kp5 => LogicalKey::Character('5'),
        Keycode::Kp6 => LogicalKey::Character('6'),
        Keycode::Kp7 => LogicalKey::Character('7'),
        Keycode::Kp8 => LogicalKey::Character('8'),
        Keycode::Kp9 => LogicalKey::Character('9'),
        Keycode::KpDivide => LogicalKey::Character('/'),
        Keycode::KpMultiply => LogicalKey::Character('*'),
        Keycode::KpMinus => LogicalKey::Character('-'),
        Keycode::KpPlus => LogicalKey::Character('+'),
        Keycode::KpPeriod => LogicalKey::Character('.'),
        Keycode::KpComma => LogicalKey::Character(','),
        Keycode::KpEnter => LogicalKey::Named(NamedKey::Enter),
        Keycode::KpEquals => LogicalKey::Character('='),
        _ => return None,
    };

    let key_location = match key {
        Keycode::LAlt | Keycode::LShift | Keycode::LCtrl => {
            KeyLocation::Left
        }

        Keycode::RAlt | Keycode::RShift | Keycode::RCtrl => {
            KeyLocation::Right
        }

        Keycode::NumLockClear
        | Keycode::Kp0
        | Keycode::Kp1
        | Keycode::Kp2
        | Keycode::Kp3
        | Keycode::Kp4
        | Keycode::Kp5
        | Keycode::Kp6
        | Keycode::Kp7
        | Keycode::Kp8
        | Keycode::Kp9
        | Keycode::KpDivide
        | Keycode::KpMultiply
        | Keycode::KpMinus
        | Keycode::KpPlus
        | Keycode::KpPeriod
        | Keycode::KpComma
        | Keycode::KpEnter
        | Keycode::KpEquals
        | Keycode::KpLeftParen
        | Keycode::KpRightParen => KeyLocation::Numpad,

        _ => KeyLocation::Standard,
    };

    Some(KeyDescriptor {
        physical_key,
        logical_key,
        key_location,
    })
}

pub fn sdl2_gamebtn_2_desc(button: Button, dpad2wasd:bool)-> Keycode {
    if dpad2wasd {
        match button {
            Button::A => Keycode::A,
            Button::B => Keycode::S,
            Button::X => Keycode::U,
            Button::Y => Keycode::J,
            Button::DPadUp => Keycode::W,
            Button::DPadDown => Keycode::S,
            Button::DPadLeft => Keycode::A,
            Button::DPadRight => Keycode::D,
            Button::LeftShoulder => Keycode::A,//L1
            Button::RightShoulder => Keycode::D,//R1
            Button::Paddle1 => Keycode::W,//L2
            Button::Paddle2 => Keycode::S,//R2
            Button::LeftStick => Keycode::O,//L3
            Button::RightStick => Keycode::L,//R3
            Button::Start => Keycode::I,
            Button::Back => Keycode::K,
            _ => Keycode::Num5,
        }
    }
    else {
        match button {
            Button::A => Keycode::A,
            Button::B => Keycode::S,
            Button::X => Keycode::U,
            Button::Y => Keycode::J,
            Button::DPadUp => Keycode::Up,
            Button::DPadDown => Keycode::Down,
            Button::DPadLeft => Keycode::Left,
            Button::DPadRight => Keycode::Right,
            Button::LeftShoulder => Keycode::A,
            Button::RightShoulder => Keycode::D,
            Button::Paddle1 => Keycode::W,
            Button::Paddle2 => Keycode::S,
            Button::LeftStick => Keycode::O,
            Button::RightStick => Keycode::L,
            Button::Start => Keycode::I,
            Button::Back => Keycode::K,
            _ => Keycode::Num5,
        }
    }    
}

use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub struct KeyMap {
    mappings: HashMap<Button, Keycode>,
    left_mouse: Button,
}

impl KeyMap {
    pub fn empty() -> Self {
        Self {
            mappings: HashMap::new(),
            left_mouse: Button::Y,
        }
    }

    pub fn button_to_keycode(&self, button: Button, dpad2wasd:bool) -> Keycode {
        if let Some(&kc) = self.mappings.get(&button) {
            return kc;
        }
        sdl2_gamebtn_2_desc(button, dpad2wasd)
    }

    pub fn is_mouse_button(&self, button: Button, use_mouse: bool) -> bool {
        use_mouse && self.left_mouse == button
    }

    pub fn is_mouse_direction(button: Button, use_mouse: bool) -> bool {
        use_mouse && matches!(button, Button::DPadUp | Button::DPadDown | Button::DPadLeft | Button::DPadRight)
    }

    pub fn load<P: AsRef<Path>>(path: P) -> Option<Self> {
        let content = fs::read_to_string(path.as_ref()).ok()?;
        Self::parse(&content)
    }

    fn parse(content: &str) -> Option<Self> {
        let mut mappings = HashMap::new();
        // Match the same printed X label as parse_button("X").
        let mut left_mouse = Button::Y;
        let mut has_mouse_mapping = false;

        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((btn_str, key_str)) = line.split_once('=') {
                let btn_str = btn_str.trim();
                let key_str = key_str.trim();
                if btn_str == "LeftMouse" {
                    if let Some(button) = parse_button(key_str) {
                        left_mouse = button;
                        has_mouse_mapping = true;
                    } else {
                        log::warn!("Unknown mouse button name in keymap: {}", key_str);
                    }
                    continue;
                }
                if let Some(button) = parse_button(btn_str) {
                    if let Some(keycode) = parse_keycode(key_str) {
                        mappings.insert(button, keycode);
                    } else {
                        log::warn!("Unknown key name in keymap: {}", key_str);
                    }
                } else {
                    log::warn!("Unknown button name in keymap: {}", btn_str);
                }
            }
        }

        if mappings.is_empty() && !has_mouse_mapping {
            return None;
        }
        Some(Self { mappings, left_mouse })
    }
}

fn parse_button(s: &str) -> Option<Button> {
    match s {
        //由于掌机手柄的X,Y和A,B是反的，这里直接交换了映射
        "A" => Some(Button::B),
        "B" => Some(Button::A),
        "X" => Some(Button::Y),
        "Y" => Some(Button::X),
        "L" => Some(Button::LeftShoulder),
        "R" => Some(Button::RightShoulder),
        "L2" => Some(Button::Paddle1),
        "R2" => Some(Button::Paddle2),
        "L3" => Some(Button::LeftStick),
        "R3" => Some(Button::RightStick),
        "Start" => Some(Button::Start),
        "Select" => Some(Button::Back),
        _ => None,
    }
}

fn parse_keycode(s: &str) -> Option<Keycode> {
    match s {
        "A" => Some(Keycode::A),
        "B" => Some(Keycode::B),
        "C" => Some(Keycode::C),
        "D" => Some(Keycode::D),
        "E" => Some(Keycode::E),
        "F" => Some(Keycode::F),
        "G" => Some(Keycode::G),
        "H" => Some(Keycode::H),
        "I" => Some(Keycode::I),
        "J" => Some(Keycode::J),
        "K" => Some(Keycode::K),
        "L" => Some(Keycode::L),
        "M" => Some(Keycode::M),
        "N" => Some(Keycode::N),
        "O" => Some(Keycode::O),
        "P" => Some(Keycode::P),
        "Q" => Some(Keycode::Q),
        "R" => Some(Keycode::R),
        "S" => Some(Keycode::S),
        "T" => Some(Keycode::T),
        "U" => Some(Keycode::U),
        "V" => Some(Keycode::V),
        "W" => Some(Keycode::W),
        "X" => Some(Keycode::X),
        "Y" => Some(Keycode::Y),
        "Z" => Some(Keycode::Z),
        "Num0" => Some(Keycode::Num0),
        "Num1" => Some(Keycode::Num1),
        "Num2" => Some(Keycode::Num2),
        "Num3" => Some(Keycode::Num3),
        "Num4" => Some(Keycode::Num4),
        "Num5" => Some(Keycode::Num5),
        "Num6" => Some(Keycode::Num6),
        "Num7" => Some(Keycode::Num7),
        "Num8" => Some(Keycode::Num8),
        "Num9" => Some(Keycode::Num9),
        "Up" => Some(Keycode::Up),
        "Down" => Some(Keycode::Down),
        "Left" => Some(Keycode::Left),
        "Right" => Some(Keycode::Right),
        "Space" => Some(Keycode::Space),
        "Return" => Some(Keycode::Return),
        "Enter" => Some(Keycode::Return),
        "Escape" => Some(Keycode::Escape),
        "Esc" => Some(Keycode::Escape),
        "Tab" => Some(Keycode::Tab),
        "Backspace" => Some(Keycode::Backspace),
        "Delete" => Some(Keycode::Delete),
        "LCtrl" => Some(Keycode::LCtrl),
        "RCtrl" => Some(Keycode::RCtrl),
        "LShift" => Some(Keycode::LShift),
        "RShift" => Some(Keycode::RShift),
        "LAlt" => Some(Keycode::LAlt),
        "RAlt" => Some(Keycode::RAlt),
        "F1" => Some(Keycode::F1),
        "F2" => Some(Keycode::F2),
        "F3" => Some(Keycode::F3),
        "F4" => Some(Keycode::F4),
        "F5" => Some(Keycode::F5),
        "F6" => Some(Keycode::F6),
        "F7" => Some(Keycode::F7),
        "F8" => Some(Keycode::F8),
        "F9" => Some(Keycode::F9),
        "F10" => Some(Keycode::F10),
        "F11" => Some(Keycode::F11),
        "F12" => Some(Keycode::F12),
        "Comma" => Some(Keycode::Comma),
        "Period" => Some(Keycode::Period),
        "Slash" => Some(Keycode::Slash),
        "Backslash" => Some(Keycode::Backslash),
        "Semicolon" => Some(Keycode::Semicolon),
        "Quote" => Some(Keycode::Quote),
        "LeftBracket" => Some(Keycode::LeftBracket),
        "RightBracket" => Some(Keycode::RightBracket),
        "Minus" => Some(Keycode::Minus),
        "Equals" => Some(Keycode::Equals),
        "Backquote" => Some(Keycode::Backquote),
        "Kp0" => Some(Keycode::Kp0),
        "Kp1" => Some(Keycode::Kp1),
        "Kp2" => Some(Keycode::Kp2),
        "Kp3" => Some(Keycode::Kp3),
        "Kp4" => Some(Keycode::Kp4),
        "Kp5" => Some(Keycode::Kp5),
        "Kp6" => Some(Keycode::Kp6),
        "Kp7" => Some(Keycode::Kp7),
        "Kp8" => Some(Keycode::Kp8),
        "Kp9" => Some(Keycode::Kp9),
        "KpDivide" => Some(Keycode::KpDivide),
        "KpMultiply" => Some(Keycode::KpMultiply),
        "KpMinus" => Some(Keycode::KpMinus),
        "KpPlus" => Some(Keycode::KpPlus),
        "KpPeriod" => Some(Keycode::KpPeriod),
        "KpComma" => Some(Keycode::KpComma),
        "KpEnter" => Some(Keycode::KpEnter),
        "KpEquals" => Some(Keycode::KpEquals),
        "NumLockClear" => Some(Keycode::NumLockClear),
        "Home" => Some(Keycode::Home),
        "End" => Some(Keycode::End),
        "PageUp" => Some(Keycode::PageUp),
        "PageDown" => Some(Keycode::PageDown),
        "Insert" => Some(Keycode::Insert),
        "Pause" => Some(Keycode::Pause),
        "CapsLock" => Some(Keycode::CapsLock),
        "ScrollLock" => Some(Keycode::ScrollLock),
        _ => None,
    }
}



// 定义虚拟鼠标的状态结构体
#[derive(Debug)]
pub struct VirtualMouse {
    dpad_up: bool,
    dpad_down: bool,
    dpad_left: bool,
    dpad_right: bool,

    pub x: f32,
    pub y: f32,
    // 当前的移动速度（像素/秒）
    vx: f32,
    vy: f32,
    stick_vx: f32,
    stick_vy: f32,
    last_update: Instant,
    // 配置参数
    pub max_speed: f32,               // 十字键最大速度（像素/秒）
    pub acceleration: f32,            // 十字键加速度（像素/秒²）
    pub friction: f32,                // 十字键松开后的阻尼率（/秒）

    pub stick_curve: f32,             // 摇杆响应曲线幂次 (1.0=线性[直出直入，轻推就挺快], 2.0=平方[轻推很慢，后半段加速明显])
    pub stick_responsiveness: f32,    // 速度逼近目标的指数响应率（/秒）
    pub stick_max_speed_x: f32,       // 摇杆 X 轴最大速度（像素/秒）
    pub stick_max_speed_y: f32,       // 摇杆 Y 轴最大速度（像素/秒）

    stick_centers: [i16; 4],
    left_stick_x : i16,
    left_stick_y : i16,
    right_stick_x : i16,
    right_stick_y : i16,
}

impl VirtualMouse {
    pub fn new(start_x: f32, start_y: f32) -> Self {
        VirtualMouse {
            dpad_up: false,
            dpad_down: false,
            dpad_left: false,
            dpad_right: false,
            x: start_x,
            y: start_y,
            vx: 0.0,
            vy: 0.0,
            stick_vx: 0.0,
            stick_vy: 0.0,
            last_update: Instant::now(),
            max_speed: 840.0,            // 等价于原来 60 FPS 下的 14 像素/帧，最大像素/秒
            acceleration: 3600.0,
            friction: 18.0,
            stick_curve: 1.5,            // 略高于线性，轻推有区分度，越大，轻推越精细
            stick_responsiveness: 15.0,  // 越大越跟手，越小越柔和
            stick_max_speed_x: 840.0,   // 最大横向像素/秒
            stick_max_speed_y: 840.0,
            stick_centers: [0; 4],
            left_stick_x :0,
            left_stick_y :0,
            right_stick_x :0,
            right_stick_y :0,
        }
    }

    pub fn handle_key_down(&mut self, keycode: Keycode) {
        match keycode {
            Keycode::Up => self.dpad_up = true,
            Keycode::Down => self.dpad_down = true,
            Keycode::Left => self.dpad_left = true,
            Keycode::Right => self.dpad_right = true,
            _ => {}
        }
    }

    pub fn handle_key_up(&mut self, keycode: Keycode) {
        match keycode {
            Keycode::Up => self.dpad_up = false,
            Keycode::Down => self.dpad_down = false,
            Keycode::Left => self.dpad_left = false,
            Keycode::Right => self.dpad_right = false,
            _ => {}
        }
    }

    pub fn handle_button_down(&mut self, button: Button) {
        match button {
            // Button::A => self.a = true,
            // Button::B => self.b = true,
            // Button::X => self.x = true,
            // Button::Y => self.y = true,
            // Button::LeftShoulder => self.left_bumper = true,
            // Button::RightShoulder => self.right_bumper = true,
            // Button::Start => self.start = true,
            // Button::Back => self.back = true,
            Button::DPadUp => self.dpad_up = true,
            Button::DPadDown => self.dpad_down = true,
            Button::DPadLeft => self.dpad_left = true,
            Button::DPadRight => self.dpad_right = true,
            _ => {}
        }
    }

    pub fn handle_button_up(&mut self, button: Button) {
        match button {
            // Button::A => self.a = false,
            // Button::B => self.b = false,
            // Button::X => self.x = false,
            // Button::Y => self.y = false,
            // Button::Start => self.start = false,
            // Button::Back => self.back = false,
            // Button::LeftShoulder => self.left_bumper = false,
            // Button::RightShoulder => self.right_bumper = false,

            Button::DPadUp => self.dpad_up = false,
            Button::DPadDown => self.dpad_down = false,
            Button::DPadLeft => self.dpad_left = false,
            Button::DPadRight => self.dpad_right = false,
            _ => {}
        }
    }

    pub fn handle_axis(&mut self, axis: Axis, value: i16){
        match axis {
            Axis::LeftX => self.left_stick_x = value,
            Axis::LeftY => self.left_stick_y = value,
            Axis::RightX => self.right_stick_x = value,
            Axis::RightY => self.right_stick_y = value,
            _ => {}
        }
    }

    /// Calibrate with both sticks released when the controller is connected.
    pub fn calibrate_sticks(&mut self, centers: [i16; 4]) {
        self.stick_centers = centers;
        [self.left_stick_x, self.left_stick_y, self.right_stick_x, self.right_stick_y] = centers;
        self.stick_vx = 0.0;
        self.stick_vy = 0.0;
    }

    fn normalize_axis(value: i16, center: i16) -> f32 {
        let delta = value as f32 - center as f32;
        let range = if delta >= 0.0 {
            i16::MAX as f32 - center as f32
        } else {
            center as f32 - i16::MIN as f32
        };
        if range == 0.0 { 0.0 } else { (delta / range).clamp(-1.0, 1.0) }
    }

    // 两个摇杆分别应用死区和曲线，合并后限制速度，避免同向操作加倍。
    fn sticks_normalized(&self) -> (f32, f32) {
        let left = self.normalize_stick(self.left_stick_x, self.left_stick_y, 0);
        let right = self.normalize_stick(self.right_stick_x, self.right_stick_y, 2);
        let x = left.0 + right.0;
        let y = left.1 + right.1;
        let scale = x.hypot(y).max(1.0);
        (x / scale, y / scale)
    }

    fn normalize_stick(&self, x: i16, y: i16, offset: usize) -> (f32, f32) {
        let fx = Self::normalize_axis(x, self.stick_centers[offset]);
        let fy = Self::normalize_axis(y, self.stick_centers[offset + 1]);
        let magnitude = fx.hypot(fy);

        if magnitude <= DEAD_ZONE {
            return (0.0, 0.0);
        }

        let remapped_magnitude = ((magnitude.min(1.0) - DEAD_ZONE) / (1.0 - DEAD_ZONE))
            .clamp(0.0, 1.0)
            .powf(self.stick_curve);

        (
            fx / magnitude * remapped_magnitude,
            fy / magnitude * remapped_magnitude,
        )
    }

    pub fn reset_timing(&mut self) {
        self.last_update = Instant::now();
    }


    /// 核心函数：根据手柄按钮状态更新鼠标坐标
    /// 
    /// 参数:
    /// - `screen_w`, `screen_h`: 屏幕边界，防止越界
    /// 
    /// 返回: 更新后的 (x, y) 坐标
    pub fn update(&mut self, screen_w: f32, screen_h: f32) -> (f32, f32) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_update)
            .as_secs_f32()
            .min(MAX_UPDATE_DELTA_SECONDS);
        self.last_update = now;

        let mut input_x = 0.0;
        let mut input_y = 0.0;

        // 1. 解析输入：只处理上下左右四个方向键
        if self.dpad_up {
            input_y -= 1.0;
        }
        if self.dpad_down {
            input_y += 1.0;
        }
        if self.dpad_left {
            input_x -= 1.0;
        }
        if self.dpad_right {
            input_x += 1.0;
        }

        // 对角线十字键输入也限制在单位圆内。
        let input_magnitude = f32::hypot(input_x, input_y);
        if input_magnitude > 1.0 {
            input_x /= input_magnitude;
            input_y /= input_magnitude;
        }

        // 2. 以时间为基准应用十字键加速度和阻尼。
        if input_x != 0.0 {
            self.vx += input_x * self.acceleration * dt;
        } else {
            self.vx *= (-self.friction * dt).exp();
        }

        if input_y != 0.0 {
            self.vy += input_y * self.acceleration * dt;
        } else {
            self.vy *= (-self.friction * dt).exp();
        }

        // 3. 限制最大速度 (Clamping)
        self.vx = self.vx.clamp(-self.max_speed, self.max_speed);
        self.vy = self.vy.clamp(-self.max_speed, self.max_speed);

        // 4. 停止微小移动 (避免浮点数误差导致永远不停)
        if self.vx.abs() < STOP_SPEED { self.vx = 0.0; }
        if self.vy.abs() < STOP_SPEED { self.vy = 0.0; }

        // 5. 摇杆速度使用与帧率无关的指数平滑，松开时也会平滑减速。
        let (stick_x, stick_y) = self.sticks_normalized();
        let target_stick_vx = stick_x * self.stick_max_speed_x;
        let target_stick_vy = stick_y * self.stick_max_speed_y;
        let response_x = if target_stick_vx == 0.0 {
            self.stick_responsiveness * STICK_RELEASE_RESPONSE_MULTIPLIER
        } else {
            self.stick_responsiveness
        };
        let response_y = if target_stick_vy == 0.0 {
            self.stick_responsiveness * STICK_RELEASE_RESPONSE_MULTIPLIER
        } else {
            self.stick_responsiveness
        };
        let stick_alpha_x = 1.0 - (-response_x * dt).exp();
        let stick_alpha_y = 1.0 - (-response_y * dt).exp();

        self.stick_vx += (target_stick_vx - self.stick_vx) * stick_alpha_x;
        self.stick_vy += (target_stick_vy - self.stick_vy) * stick_alpha_y;

        if target_stick_vx == 0.0 && self.stick_vx.abs() < STOP_SPEED {
            self.stick_vx = 0.0;
        }
        if target_stick_vy == 0.0 && self.stick_vy.abs() < STOP_SPEED {
            self.stick_vy = 0.0;
        }

        // 6. 按经过的实际时间更新亚像素位置。
        self.x += (self.vx + self.stick_vx) * dt;
        self.y += (self.vy + self.stick_vy) * dt;

        // 7. 边界检查 (防止移出屏幕)
        self.x = self.x.clamp(15.0, screen_w - 15.0);
        self.y = self.y.clamp(15.0, screen_h - 15.0);

        (self.x, self.y)
    }
}

#[cfg(test)]
mod mouse_mapping_tests {
    use super::*;

    #[test]
    fn defaults_and_old_configs_keep_x_as_mouse_only_in_mouse_mode() {
        for map in [KeyMap::empty(), KeyMap::parse("A=K").unwrap(), KeyMap::parse("LeftMouse=X").unwrap()] {
            let x = parse_button("X").unwrap();
            assert!(map.is_mouse_button(x, true));
            assert!(!map.is_mouse_button(x, false));
            assert!(!map.is_mouse_button(parse_button("B").unwrap(), true));
            assert!(KeyMap::is_mouse_direction(Button::DPadUp, true));
            assert!(!KeyMap::is_mouse_direction(Button::DPadUp, false));
        }
    }

    #[test]
    fn mouse_mapping_can_coexist_with_normal_mapping_and_trigger() {
        let map = KeyMap::parse("LeftMouse=L2\nY=J\nB=Space").unwrap();
        assert!(map.is_mouse_button(Button::Paddle1, true));
        assert!(!map.is_mouse_button(parse_button("Y").unwrap(), true));
        assert_eq!(map.button_to_keycode(parse_button("Y").unwrap(), false), Keycode::J);
        assert_eq!(map.button_to_keycode(parse_button("B").unwrap(), false), Keycode::Space);
        assert!(KeyMap::parse("LeftMouse=Y").is_some());
        assert!(KeyMap::parse("LeftMouse=Invalid").is_none());
    }
}

#[cfg(test)]
mod dual_stick_tests {
    use super::*;

    #[test]
    fn either_stick_moves_and_recenters_independently() {
        for (x_axis, y_axis) in [(Axis::LeftX, Axis::LeftY), (Axis::RightX, Axis::RightY)] {
            let mut mouse = VirtualMouse::new(100.0, 100.0);
            mouse.handle_axis(x_axis, i16::MAX);
            assert_eq!(mouse.sticks_normalized(), (1.0, 0.0));
            mouse.handle_axis(x_axis, 0);
            mouse.handle_axis(y_axis, i16::MIN);
            assert_eq!(mouse.sticks_normalized(), (0.0, -1.0));
            mouse.handle_axis(y_axis, 1000);
            assert_eq!(mouse.sticks_normalized(), (0.0, 0.0));
        }
    }

    #[test]
    fn combined_sticks_are_bounded_and_do_not_overwrite_each_other() {
        let mut mouse = VirtualMouse::new(100.0, 100.0);
        mouse.handle_axis(Axis::LeftX, i16::MAX);
        mouse.handle_axis(Axis::RightX, i16::MAX);
        assert_eq!(mouse.sticks_normalized(), (1.0, 0.0));
        mouse.handle_axis(Axis::RightX, i16::MIN);
        assert_eq!(mouse.sticks_normalized(), (0.0, 0.0));
        mouse.handle_axis(Axis::RightX, 0);
        assert_eq!(mouse.sticks_normalized(), (1.0, 0.0));
        mouse.handle_axis(Axis::RightY, i16::MAX);
        let (x, y) = mouse.sticks_normalized();
        assert!(x > 0.0 && y > 0.0);
        assert!((x.hypot(y) - 1.0).abs() < 0.00001);
    }
}

#[cfg(test)]
mod stick_calibration_tests {
    use super::*;
    #[test]
    fn offset_center_stops_drift_and_preserves_full_range() {
        let mut mouse = VirtualMouse::new(100.0, 100.0);
        mouse.calibrate_sticks([0, 0, -8736, -12376]);
        assert_eq!(mouse.sticks_normalized(), (0.0, 0.0));
        mouse.handle_axis(Axis::RightX, i16::MAX);
        assert_eq!(mouse.sticks_normalized(), (1.0, 0.0));
        mouse.handle_axis(Axis::RightX, i16::MIN);
        assert_eq!(mouse.sticks_normalized(), (-1.0, 0.0));
        mouse.handle_axis(Axis::RightX, -8700);
        mouse.handle_axis(Axis::RightY, -12300);
        assert_eq!(mouse.sticks_normalized(), (0.0, 0.0));
        mouse.handle_axis(Axis::LeftY, i16::MAX);
        assert_eq!(mouse.sticks_normalized(), (0.0, 1.0));
    }
}
