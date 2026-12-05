use std::collections::HashMap;
use std::fmt::Display;

use serde::{Deserialize, Serialize};

use crate::debug::DebugSource;
use crate::debug::Debuggable;
use crate::debug::Snapshottable;
use crate::debug::event::MemoryDebugEvent;
use crate::debug::view::MemoryDebugView;
use crate::system::clock::MasterClockTick;

pub trait MemRead {
    // TODO: implement reading entire 4K pages at once for debug views
    fn read_byte(&self, address: usize) -> u8;

    fn read_word(&self, address: usize) -> u16 {
        let low_byte = self.read_byte(address);
        let high_byte = self.read_byte(address + 1);
        u16::from_le_bytes([low_byte, high_byte])
    }
}

pub trait MemWrite {
    fn write_byte(&mut self, address: usize, value: u8);

    fn write_word(&mut self, address: usize, value: u16) {
        let bytes = value.to_le_bytes();
        self.write_byte(address, bytes[0]);
        self.write_byte(address + 1, bytes[1]);
    }
}

pub trait MemManage {
    fn enable_lower_rom(&mut self, enable: bool);

    fn enable_upper_rom(&mut self, enable: bool);

    fn select_upper_rom(&mut self, upper_rom_nr: u8);

    fn force_base_ram_read(&mut self, force: bool);

    fn set_extended_ram_config(&mut self, bank: u8, config: u8);
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub enum RomSlot {
    Lower,
    Upper(u8),
}

impl Display for RomSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RomSlot::Lower => write!(f, "Lower ROM"),
            RomSlot::Upper(nr) => write!(f, "Upper ROM {}", nr),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Rom {
    #[serde(rename = "rom")]
    data: Vec<u8>,
    address_mask: usize,
    master_clock: MasterClockTick,
}

impl Rom {
    pub fn step(&mut self, master_clock: MasterClockTick) {
        self.master_clock = master_clock;
    }

    pub fn from_bytes(bytes: &[u8]) -> Rom {
        // TODO: better error handling
        // TODO: check ROM size (should be 16k)
        let data = bytes.to_vec();
        debug_assert!(data.len().is_power_of_two());
        let address_mask = data.len() - 1;
        let master_clock = MasterClockTick::default();

        Rom {
            data,
            address_mask,
            master_clock,
        }
    }
}

impl MemRead for Rom {
    fn read_byte(&self, address: usize) -> u8 {
        let address = address & self.address_mask;
        let value = self.data[address];
        self.emit_debug_event(
            MemoryDebugEvent::MemoryRead { address, value },
            self.master_clock,
        );

        value
    }
}

pub struct RomDebugView {
    data: Vec<u8>,
}

impl Snapshottable for Rom {
    type View = RomDebugView;

    fn debug_view(&self) -> Self::View {
        Self::View {
            data: self.data.clone(),
        }
    }
}

impl Debuggable for Rom {
    const SOURCE: DebugSource = DebugSource::Memory;
    type Event = MemoryDebugEvent;
}

#[derive(Serialize, Deserialize)]
pub struct Ram {
    #[serde(rename = "ram")]
    data: Vec<u8>,
    address_mask: usize,
    master_clock: MasterClockTick,
}

impl Ram {
    pub fn new(size: usize) -> Ram {
        let data = vec![0; size];
        debug_assert!(data.len().is_power_of_two());
        let address_mask = data.len() - 1;
        let master_clock = MasterClockTick::default();

        Ram {
            data,
            address_mask,
            master_clock,
        }
    }

    pub fn from_bytes(size: usize, bytes: &[u8], offset: usize) -> Ram {
        // TODO: better error handling
        // TODO: check if ROM fits
        let mut ram = Ram::new(size);

        for (i, byte) in bytes.iter().enumerate() {
            ram.write_byte(offset + i, *byte);
        }

        ram
    }

    pub fn step(&mut self, master_clock: MasterClockTick) {
        self.master_clock = master_clock;
    }
}

impl MemRead for Ram {
    fn read_byte(&self, address: usize) -> u8 {
        let address = address & self.address_mask;
        let value = self.data[address];
        self.emit_debug_event(
            MemoryDebugEvent::MemoryRead { address, value },
            self.master_clock,
        );

        value
    }
}

impl MemWrite for Ram {
    fn write_byte(&mut self, address: usize, value: u8) {
        let address = address & self.address_mask;
        let was = self.data[address];
        self.data[address] = value;
        self.emit_debug_event(
            MemoryDebugEvent::MemoryWritten {
                address,
                is: value,
                was,
            },
            self.master_clock,
        );
    }
}

// TODO: can we get rid of this empty impl? Currently required for bus writes.
impl MemManage for Ram {
    fn enable_lower_rom(&mut self, _enable: bool) {}

    fn enable_upper_rom(&mut self, _enable: bool) {}

    fn select_upper_rom(&mut self, _upper_rom_nr: u8) {}

    fn force_base_ram_read(&mut self, _force: bool) {}

    fn set_extended_ram_config(&mut self, _bank: u8, _config: u8) {}
}

pub struct RamDebugView {
    data: Vec<u8>,
}

impl Snapshottable for Ram {
    type View = RamDebugView;

    fn debug_view(&self) -> Self::View {
        Self::View {
            data: self.data.clone(),
        }
    }
}

impl Debuggable for Ram {
    const SOURCE: DebugSource = DebugSource::Memory;
    type Event = MemoryDebugEvent;
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryCpcX64 {
    #[serde(flatten)]
    ram: Ram,
    #[serde(flatten)]
    lower_rom: Rom,
    lower_rom_enabled: bool,
    upper_roms: HashMap<u8, Rom>,
    selected_upper_rom: u8,
    upper_rom_enabled: bool,
    ram_read_forced: bool,
}

impl MemoryCpcX64 {
    pub fn new(roms: HashMap<RomSlot, Vec<u8>>) -> Self {
        let lower_rom = match roms.get(&RomSlot::Lower) {
            Some(lower_rom_bytes) => Rom::from_bytes(lower_rom_bytes),
            None => Rom::from_bytes(&vec![0; 0x4000]),
        };

        let mut upper_roms = HashMap::new();
        for (slot, image) in roms {
            if let RomSlot::Upper(n) = slot {
                upper_roms.insert(n, Rom::from_bytes(&image));
            }
        }

        MemoryCpcX64 {
            ram: Ram::new(0x10000),
            lower_rom,
            lower_rom_enabled: true,
            upper_roms,
            selected_upper_rom: 0,
            upper_rom_enabled: true,
            ram_read_forced: false,
        }
    }

    fn debug_view_common(&self) -> MemoryDebugView {
        let ram = self.ram.debug_view().data;
        let extended_ram = vec![];
        let extended_ram_bank = 0;
        let extended_ram_config = 0;
        let lower_rom = self.lower_rom.debug_view().data;
        let lower_rom_enabled = self.lower_rom_enabled;
        let mut upper_roms = HashMap::new();
        for (key, rom) in &self.upper_roms {
            upper_roms.insert(*key, rom.debug_view().data);
        }
        let selected_upper_rom = self.selected_upper_rom;
        let upper_rom_enabled = self.upper_rom_enabled;
        let composite_ram = vec![];
        let composite_rom_ram = vec![];

        MemoryDebugView {
            ram,
            extended_ram,
            extended_ram_bank,
            extended_ram_config,
            lower_rom,
            lower_rom_enabled,
            upper_roms,
            selected_upper_rom,
            upper_rom_enabled,
            composite_ram,
            composite_rom_ram,
        }
    }

    fn debug_view_composite_rom_ram(&self, composite_ram: &[u8]) -> Vec<u8> {
        let mut composite_rom_ram = composite_ram.to_vec();

        if self.lower_rom_enabled {
            let lower_rom_data = self.lower_rom.debug_view().data;
            composite_rom_ram[0x0000..0x4000].copy_from_slice(&lower_rom_data);
        }

        if self.upper_rom_enabled
            && let Some(upper_rom) = self.upper_roms.get(&self.selected_upper_rom)
        {
            let upper_rom_data = upper_rom.debug_view().data;
            composite_rom_ram[0xC000..0x10000].copy_from_slice(&upper_rom_data);
        }

        composite_rom_ram
    }
}

impl Default for MemoryCpcX64 {
    fn default() -> Self {
        Self::new(HashMap::new())
    }
}

impl MemRead for MemoryCpcX64 {
    fn read_byte(&self, address: usize) -> u8 {
        if self.ram_read_forced {
            return self.ram.read_byte(address);
        }

        // TODO: define proper constants
        if self.lower_rom_enabled && address < 0x4000 {
            return self.lower_rom.read_byte(address);
        }

        if self.upper_rom_enabled && address >= 0xc000 {
            match self.upper_roms.get(&self.selected_upper_rom) {
                Some(upper_rom) => {
                    return upper_rom.read_byte(address - 0xc000);
                }
                None => {
                    return self.ram.read_byte(address);
                }
            }
        }

        self.ram.read_byte(address)
    }
}

impl MemWrite for MemoryCpcX64 {
    fn write_byte(&mut self, address: usize, value: u8) {
        self.ram.write_byte(address, value);
    }
}

impl MemManage for MemoryCpcX64 {
    fn enable_lower_rom(&mut self, enable: bool) {
        self.lower_rom_enabled = enable;
    }

    fn enable_upper_rom(&mut self, enable: bool) {
        self.upper_rom_enabled = enable;
    }

    fn select_upper_rom(&mut self, upper_rom_nr: u8) {
        self.selected_upper_rom = upper_rom_nr;
    }

    fn force_base_ram_read(&mut self, force: bool) {
        self.ram_read_forced = force;
    }

    fn set_extended_ram_config(&mut self, _bank: u8, _config: u8) {}
}

impl Snapshottable for MemoryCpcX64 {
    type View = MemoryDebugView;

    fn debug_view(&self) -> Self::View {
        let common = self.debug_view_common();
        let composite_ram = common.ram.clone();
        let composite_rom_ram = self.debug_view_composite_rom_ram(&composite_ram);

        MemoryDebugView {
            composite_ram,
            composite_rom_ram,
            ..common
        }
    }
}

impl Debuggable for MemoryCpcX64 {
    const SOURCE: DebugSource = DebugSource::Memory;
    type Event = MemoryDebugEvent;
}

#[derive(Serialize, Deserialize)]
pub struct MemoryCpc6128 {
    memory: MemoryCpcX64,
    extended_ram: Ram,
    extended_ram_config: u8,
}

impl MemoryCpc6128 {
    pub fn new(roms: HashMap<RomSlot, Vec<u8>>) -> Self {
        MemoryCpc6128 {
            memory: MemoryCpcX64::new(roms),
            extended_ram: Ram::new(0x10000),
            extended_ram_config: 0,
        }
    }

    /// Returns a tuple of (is_extended_ram, mapped_address)
    fn map_address(&self, address: usize) -> (bool, usize) {
        match self.extended_ram_config {
            0 => {
                return (false, address);
            }
            1 => {
                if address >= 0xc000 {
                    return (true, address);
                }
            }
            2 => {
                return (true, address);
            }
            3 => {
                if (0x4000..0x8000).contains(&address) {
                    return (false, address + 0x8000);
                }
                if address >= 0xc000 {
                    return (true, address);
                }
            }
            4 => {
                if (0x4000..0x8000).contains(&address) {
                    return (true, address - 0x4000);
                }
            }
            5 => {
                if (0x4000..0x8000).contains(&address) {
                    return (true, address);
                }
            }
            6 => {
                if (0x4000..0x8000).contains(&address) {
                    return (true, address + 0x4000);
                }
            }
            7 => {
                if (0x4000..0x8000).contains(&address) {
                    return (true, address + 0x8000);
                }
            }
            _ => unreachable!("Invalid extended RAM config: {}", self.extended_ram_config),
        }

        (false, address)
    }

    fn debug_view_composite_ram(&self, base_ram: &[u8], extended_ram: &[u8]) -> Vec<u8> {
        let mut composite_ram = base_ram.to_vec();

        for start_address in [0x0000, 0x4000, 0x8000, 0xc000] {
            let (is_extended_ram, mapped_address) = self.map_address(start_address);
            if is_extended_ram {
                composite_ram[start_address..start_address + 0x4000]
                    .copy_from_slice(&extended_ram[mapped_address..mapped_address + 0x4000]);
            }
        }

        composite_ram
    }
}

impl Default for MemoryCpc6128 {
    fn default() -> Self {
        Self::new(HashMap::new())
    }
}

impl MemRead for MemoryCpc6128 {
    fn read_byte(&self, address: usize) -> u8 {
        // The Gate Array always reads from base RAM (as in RAM config 0)
        if self.extended_ram_config == 0 || self.memory.ram_read_forced {
            return self.memory.read_byte(address);
        }

        let (is_extended_ram, mapped_address) = self.map_address(address);
        if is_extended_ram {
            self.extended_ram.read_byte(mapped_address)
        } else {
            self.memory.read_byte(mapped_address)
        }
    }

    fn read_word(&self, address: usize) -> u16 {
        if self.extended_ram_config == 0 || self.memory.ram_read_forced {
            return self.memory.read_word(address);
        }

        let (is_extended_ram, mapped_address) = self.map_address(address);
        if is_extended_ram {
            self.extended_ram.read_word(mapped_address)
        } else {
            self.memory.read_word(mapped_address)
        }
    }
}

impl MemWrite for MemoryCpc6128 {
    fn write_byte(&mut self, address: usize, value: u8) {
        if self.extended_ram_config == 0 {
            self.memory.write_byte(address, value);
            return;
        }

        let (is_extended_ram, mapped_address) = self.map_address(address);
        if is_extended_ram {
            self.extended_ram.write_byte(mapped_address, value);
        } else {
            self.memory.write_byte(mapped_address, value);
        }
    }

    fn write_word(&mut self, address: usize, value: u16) {
        if self.extended_ram_config == 0 {
            self.memory.write_word(address, value);
            return;
        }

        let (is_extended_ram, mapped_address) = self.map_address(address);
        if is_extended_ram {
            self.extended_ram.write_word(mapped_address, value);
        } else {
            self.memory.write_word(mapped_address, value);
        }
    }
}

impl MemManage for MemoryCpc6128 {
    fn enable_lower_rom(&mut self, enable: bool) {
        self.memory.enable_lower_rom(enable);
    }

    fn enable_upper_rom(&mut self, enable: bool) {
        self.memory.enable_upper_rom(enable);
    }

    fn select_upper_rom(&mut self, upper_rom_nr: u8) {
        self.memory.select_upper_rom(upper_rom_nr);
    }

    fn force_base_ram_read(&mut self, force: bool) {
        self.memory.force_base_ram_read(force);
    }

    fn set_extended_ram_config(&mut self, _bank: u8, config: u8) {
        self.extended_ram_config = config & 0x07;
    }
}

impl Snapshottable for MemoryCpc6128 {
    type View = MemoryDebugView;

    fn debug_view(&self) -> Self::View {
        let extended_ram = self.extended_ram.debug_view().data;
        let extended_ram_config = self.extended_ram_config;
        let common = self.memory.debug_view_common();
        let composite_ram = self.debug_view_composite_ram(&common.ram, &extended_ram);
        let composite_rom_ram = self.memory.debug_view_composite_rom_ram(&composite_ram);

        MemoryDebugView {
            extended_ram,
            extended_ram_config,
            composite_ram,
            composite_rom_ram,
            ..common
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum AnyMemory {
    CpcX64(MemoryCpcX64),
    Cpc6128(MemoryCpc6128),
}

impl Default for AnyMemory {
    fn default() -> Self {
        AnyMemory::CpcX64(MemoryCpcX64::default())
    }
}

impl MemRead for AnyMemory {
    fn read_byte(&self, address: usize) -> u8 {
        match self {
            AnyMemory::CpcX64(memory) => memory.read_byte(address),
            AnyMemory::Cpc6128(memory) => memory.read_byte(address),
        }
    }

    fn read_word(&self, address: usize) -> u16 {
        match self {
            AnyMemory::CpcX64(memory) => memory.read_word(address),
            AnyMemory::Cpc6128(memory) => memory.read_word(address),
        }
    }
}

impl MemWrite for AnyMemory {
    fn write_byte(&mut self, address: usize, value: u8) {
        match self {
            AnyMemory::CpcX64(memory) => memory.write_byte(address, value),
            AnyMemory::Cpc6128(memory) => memory.write_byte(address, value),
        }
    }

    fn write_word(&mut self, address: usize, value: u16) {
        match self {
            AnyMemory::CpcX64(memory) => memory.write_word(address, value),
            AnyMemory::Cpc6128(memory) => memory.write_word(address, value),
        }
    }
}

impl MemManage for AnyMemory {
    fn enable_lower_rom(&mut self, enable: bool) {
        match self {
            AnyMemory::CpcX64(memory) => memory.enable_lower_rom(enable),
            AnyMemory::Cpc6128(memory) => memory.enable_lower_rom(enable),
        }
    }

    fn enable_upper_rom(&mut self, enable: bool) {
        match self {
            AnyMemory::CpcX64(memory) => memory.enable_upper_rom(enable),
            AnyMemory::Cpc6128(memory) => memory.enable_upper_rom(enable),
        }
    }

    fn select_upper_rom(&mut self, upper_rom_nr: u8) {
        match self {
            AnyMemory::CpcX64(memory) => memory.select_upper_rom(upper_rom_nr),
            AnyMemory::Cpc6128(memory) => memory.select_upper_rom(upper_rom_nr),
        }
    }

    fn force_base_ram_read(&mut self, force: bool) {
        match self {
            AnyMemory::CpcX64(memory) => memory.force_base_ram_read(force),
            AnyMemory::Cpc6128(memory) => memory.force_base_ram_read(force),
        }
    }

    fn set_extended_ram_config(&mut self, bank: u8, config: u8) {
        match self {
            AnyMemory::CpcX64(memory) => memory.set_extended_ram_config(bank, config),
            AnyMemory::Cpc6128(memory) => memory.set_extended_ram_config(bank, config),
        }
    }
}

impl Snapshottable for AnyMemory {
    type View = MemoryDebugView;

    fn debug_view(&self) -> Self::View {
        match self {
            AnyMemory::CpcX64(memory) => memory.debug_view(),
            AnyMemory::Cpc6128(memory) => memory.debug_view(),
        }
    }
}

#[cfg(test)]
/// A test memory implementation that returns predefined values and ignores writes
#[derive(Default)]
pub struct TestMemory {
    read_values: Vec<u8>,
    current_index: std::cell::Cell<usize>,
}

#[cfg(test)]
impl TestMemory {
    pub fn new(read_values: Vec<u8>) -> Self {
        use std::cell::Cell;

        Self {
            read_values,
            current_index: Cell::new(0),
        }
    }
}

#[cfg(test)]
impl MemRead for TestMemory {
    fn read_byte(&self, _address: usize) -> u8 {
        let current_index = self.current_index.get();
        if current_index < self.read_values.len() {
            let value = self.read_values[current_index];
            self.current_index.set(current_index + 1);
            value
        } else {
            0x00 // Default value when no more data
        }
    }
}

#[cfg(test)]
impl MemWrite for TestMemory {
    fn write_byte(&mut self, _address: usize, _value: u8) {
        // Noop - writes are ignored in test memory
    }
}

#[cfg(test)]
impl MemManage for TestMemory {
    fn enable_lower_rom(&mut self, _enable: bool) {
        // Noop
    }

    fn enable_upper_rom(&mut self, _enable: bool) {
        // Noop
    }

    fn select_upper_rom(&mut self, _upper_rom_nr: u8) {
        // Noop
    }

    fn force_base_ram_read(&mut self, _force: bool) {
        // Noop
    }

    fn set_extended_ram_config(&mut self, _bank: u8, _config: u8) {
        // Noop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked_memory(config: u8) -> MemoryCpc6128 {
        let mut memory = MemoryCpc6128::new(HashMap::new());

        for (i, start_address) in [0x0000, 0x4000, 0x8000, 0xc000].iter().enumerate() {
            memory.memory.write_byte(*start_address, 0xb0 + i as u8);
            memory
                .extended_ram
                .write_byte(*start_address, 0xe0 + i as u8);
        }

        memory.enable_lower_rom(false);
        memory.enable_upper_rom(false);
        memory.set_extended_ram_config(0, config);

        memory
    }

    #[test]
    fn test_forced_base_ram_read_ignores_extended_ram_config() {
        for config in 0..8 {
            let mut memory = marked_memory(config);
            memory.enable_lower_rom(true);
            memory.enable_upper_rom(true);
            memory.force_base_ram_read(true);

            assert_eq!(memory.read_byte(0x0000), 0xb0, "config {config}");
            assert_eq!(memory.read_byte(0x4000), 0xb1, "config {config}");
            assert_eq!(memory.read_byte(0x8000), 0xb2, "config {config}");
            assert_eq!(memory.read_byte(0xc000), 0xb3, "config {config}");
        }
    }

    #[test]
    fn test_extended_ram_config_0_maps_correctly() {
        let memory = marked_memory(0);

        assert_eq!(memory.read_byte(0x0000), 0xb0);
        assert_eq!(memory.read_byte(0x4000), 0xb1);
        assert_eq!(memory.read_byte(0x8000), 0xb2);
        assert_eq!(memory.read_byte(0xc000), 0xb3);
    }

    #[test]
    fn test_extended_ram_config_1_maps_correctly() {
        let memory = marked_memory(1);

        assert_eq!(memory.read_byte(0x0000), 0xb0);
        assert_eq!(memory.read_byte(0x4000), 0xb1);
        assert_eq!(memory.read_byte(0x8000), 0xb2);
        assert_eq!(memory.read_byte(0xc000), 0xe3);
    }

    #[test]
    fn test_extended_ram_config_2_maps_correctly() {
        let memory = marked_memory(2);

        assert_eq!(memory.read_byte(0x0000), 0xe0);
        assert_eq!(memory.read_byte(0x4000), 0xe1);
        assert_eq!(memory.read_byte(0x8000), 0xe2);
        assert_eq!(memory.read_byte(0xc000), 0xe3);
    }

    #[test]
    fn test_extended_ram_config_3_maps_correctly() {
        let memory = marked_memory(3);

        assert_eq!(memory.read_byte(0x0000), 0xb0);
        assert_eq!(memory.read_byte(0x4000), 0xb3);
        assert_eq!(memory.read_byte(0x8000), 0xb2);
        assert_eq!(memory.read_byte(0xc000), 0xe3);
    }

    #[test]
    fn test_extended_ram_config_4_maps_correctly() {
        let memory = marked_memory(4);

        assert_eq!(memory.read_byte(0x0000), 0xb0);
        assert_eq!(memory.read_byte(0x4000), 0xe0);
        assert_eq!(memory.read_byte(0x8000), 0xb2);
        assert_eq!(memory.read_byte(0xc000), 0xb3);
    }

    #[test]
    fn test_extended_ram_config_5_maps_correctly() {
        let memory = marked_memory(5);

        assert_eq!(memory.read_byte(0x0000), 0xb0);
        assert_eq!(memory.read_byte(0x4000), 0xe1);
        assert_eq!(memory.read_byte(0x8000), 0xb2);
        assert_eq!(memory.read_byte(0xc000), 0xb3);
    }

    #[test]
    fn test_extended_ram_config_6_maps_correctly() {
        let memory = marked_memory(6);

        assert_eq!(memory.read_byte(0x0000), 0xb0);
        assert_eq!(memory.read_byte(0x4000), 0xe2);
        assert_eq!(memory.read_byte(0x8000), 0xb2);
        assert_eq!(memory.read_byte(0xc000), 0xb3);
    }

    #[test]
    fn test_extended_ram_config_7_maps_correctly() {
        let memory = marked_memory(7);

        assert_eq!(memory.read_byte(0x0000), 0xb0);
        assert_eq!(memory.read_byte(0x4000), 0xe3);
        assert_eq!(memory.read_byte(0x8000), 0xb2);
        assert_eq!(memory.read_byte(0xc000), 0xb3);
    }
}
