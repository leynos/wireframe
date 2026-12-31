//! Independent peer byte vectors and their expected typed layout values.

use std::ops::Range;

pub(crate) mod control;

/// A protocol family represented by one native peer vector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Protocol {
    /// Hotline 1.9 transaction messages.
    Hotline,
    /// Modbus TCP application messages carried by MBAP.
    ModbusTcp,
}

/// Peer metadata available to a layout independently of its body bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Context {
    /// The vector itself is a context-free native header.
    None,
    /// The Hotline header controls parameter decoding and reply metadata.
    Hotline(HotlineHeader),
    /// The MBAP identifiers are native context for the Modbus PDU.
    Modbus { transaction_id: u16, unit_id: u8 },
}

/// The fields carried by the twenty-byte Hotline transaction header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HotlineHeader {
    /// Header flags byte.
    pub flags: u8,
    /// Whether the second header byte marks a reply.
    pub is_reply: bool,
    /// Transaction type code.
    pub transaction_type: u16,
    /// Correlation identifier.
    pub transaction_id: u32,
    /// Reply status or error code.
    pub error_code: u32,
    /// Complete parameter stream size across frames.
    pub total_size: u32,
    /// Parameter bytes present in this frame.
    pub data_size: u32,
}

impl HotlineHeader {
    /// Vary just one field of a corpus header to isolate each comparison.
    pub(crate) fn mismatches(self) -> [(&'static str, Self); 7] {
        let mut cases = [
            ("flags", self),
            ("reply marker", self),
            ("transaction type", self),
            ("transaction ID", self),
            ("error code", self),
            ("total size", self),
            ("data size", self),
        ];
        cases[0].1.flags ^= 1;
        cases[1].1.is_reply = !self.is_reply;
        cases[2].1.transaction_type ^= 1;
        cases[3].1.transaction_id ^= 1;
        cases[4].1.error_code ^= 1;
        cases[5].1.total_size ^= 1;
        cases[6].1.data_size ^= 1;
        cases
    }
}

/// A single length-delimited Hotline parameter field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Field<'a> {
    /// Peer-defined parameter tag.
    pub tag: u16,
    /// Exact field value bytes.
    pub value: &'a [u8],
}

/// Expected typed value for an independently specified byte vector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Value<'a> {
    /// A native Hotline header.
    HotlineHeader(HotlineHeader),
    /// A Hotline tagged field in isolation from the parameter count.
    HotlineTaggedField { tag: u16, value: &'a [u8] },
    /// A counted Hotline parameter stream.
    HotlineParameters { fields: &'a [Field<'a>] },
    /// Function 03 request body.
    ModbusReadRequest {
        /// Function code.
        function: u8,
        /// First holding-register address.
        start_address: u16,
        /// Number of registers to read.
        quantity: u16,
    },
    /// Successful function 03 response body.
    ModbusReadResponse {
        /// Function code.
        function: u8,
        /// Values returned in wire order.
        registers: &'a [u16],
    },
    /// Modbus exception response body.
    ModbusException {
        /// Function code with the exception bit set.
        function: u8,
        /// Peer exception code.
        exception_code: u8,
    },
}

/// One peer vector, its body view, and the typed value expected from decode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Vector {
    /// Stable case name for comparison reports.
    pub name: &'static str,
    /// Protocol whose bytes are described by this vector.
    pub protocol: Protocol,
    /// Metadata passed separately to body-layout decoding.
    pub context: Context,
    /// Expected typed layout value.
    pub value: Value<'static>,
    /// Canonical peer bytes. Full-message examples include their native envelope.
    pub wire: &'static [u8],
    /// Layout bytes within `wire` consumed by the body decoder.
    pub body_range: Range<usize>,
    /// Split Hotline frames for one logical parameter stream, when applicable.
    pub fragment_frames: Option<&'static [&'static [u8]]>,
}

const HOTLINE_ERROR_TEXT: &[u8] = b"rejected request";

const HOTLINE_ERROR_HEADER_BYTES: &[u8] = &[
    0x00, 0x01, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x16,
    0x00, 0x00, 0x00, 0x16,
];

const HOTLINE_ERROR_FRAME: &[u8] = &[
    0x00, 0x01, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x16,
    0x00, 0x00, 0x00, 0x16, 0x00, 0x01, 0x12, 0x34, 0x00, 0x10, b'r', b'e', b'j', b'e', b'c', b't',
    b'e', b'd', b' ', b'r', b'e', b'q', b'u', b'e', b's', b't',
];

const HOTLINE_ERROR_HEADER: HotlineHeader = HotlineHeader {
    flags: 0,
    is_reply: true,
    transaction_type: 0,
    transaction_id: 0x0102_0304,
    error_code: 1,
    total_size: 22,
    data_size: 22,
};

const HOTLINE_PARAMETERS_FRAME: &[u8] = &[
    0x00, 0x00, 0x00, 0x2a, 0x89, 0xab, 0xcd, 0xef, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0e,
    0x00, 0x00, 0x00, 0x0e, 0x00, 0x02, 0x00, 0x01, 0x00, 0x01, 0xa5, 0x00, 0xa0, 0x00, 0x03, 0x12,
    0x34, 0x56,
];

const HOTLINE_PARAMETERS_HEADER: HotlineHeader = HotlineHeader {
    flags: 0,
    is_reply: false,
    transaction_type: 0x002a,
    transaction_id: 0x89ab_cdef,
    error_code: 0,
    total_size: 14,
    data_size: 14,
};

const HOTLINE_TEST_FRAME: &[u8] = &[
    0x00, 0x00, 0x00, 0x2a, 0x89, 0xab, 0xcd, 0xef, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0a,
    0x00, 0x00, 0x00, 0x0a, 0x00, 0x01, 0x00, 0x20, 0x00, 0x04, b't', b'e', b's', b't',
];

const HOTLINE_TEST_HEADER: HotlineHeader = HotlineHeader {
    flags: 0,
    is_reply: false,
    transaction_type: 0x002a,
    transaction_id: 0x89ab_cdef,
    error_code: 0,
    total_size: 10,
    data_size: 10,
};

const HOTLINE_FIRST_FRAGMENT: &[u8] = &[
    0x00, 0x00, 0x00, 0x2a, 0x89, 0xab, 0xcd, 0xef, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0a,
    0x00, 0x00, 0x00, 0x05, 0x00, 0x01, 0x00, 0x20, 0x00,
];

const HOTLINE_SECOND_FRAGMENT: &[u8] = &[
    0x00, 0x00, 0x00, 0x2a, 0x89, 0xab, 0xcd, 0xef, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0a,
    0x00, 0x00, 0x00, 0x05, 0x04, b't', b'e', b's', b't',
];

const HOTLINE_TEST_FRAMES: &[&[u8]] = &[HOTLINE_FIRST_FRAGMENT, HOTLINE_SECOND_FRAGMENT];

const ASSEMBLED_FIELDS: &[Field<'static>] = &[
    Field {
        tag: 0x0001,
        value: &[0xa5],
    },
    Field {
        tag: 0x00a0,
        value: &[0x12, 0x34, 0x56],
    },
];

const TEST_FIELDS: &[Field<'static>] = &[Field {
    tag: 0x0020,
    value: b"test",
}];
const REGISTER_VALUES: &[u16] = &[0x1234, 0x5678];

/// Independent native vectors shared by the Deku and generated-reader controls.
pub const VECTOR_CASES: &[Vector] = &[
    Vector {
        name: "hotline-20-byte-header",
        protocol: Protocol::Hotline,
        context: Context::None,
        value: Value::HotlineHeader(HOTLINE_ERROR_HEADER),
        wire: HOTLINE_ERROR_HEADER_BYTES,
        body_range: 0..20,
        fragment_frames: None,
    },
    Vector {
        name: "hotline-tagged-error-field",
        protocol: Protocol::Hotline,
        context: Context::Hotline(HOTLINE_ERROR_HEADER),
        value: Value::HotlineTaggedField {
            tag: 0x1234,
            value: HOTLINE_ERROR_TEXT,
        },
        wire: HOTLINE_ERROR_FRAME,
        body_range: 22..42,
        fragment_frames: None,
    },
    Vector {
        name: "hotline-assembled-parameters",
        protocol: Protocol::Hotline,
        context: Context::Hotline(HOTLINE_PARAMETERS_HEADER),
        value: Value::HotlineParameters {
            fields: ASSEMBLED_FIELDS,
        },
        wire: HOTLINE_PARAMETERS_FRAME,
        body_range: 20..34,
        fragment_frames: None,
    },
    Vector {
        name: "hotline-fragmented-assembled-parameters",
        protocol: Protocol::Hotline,
        context: Context::Hotline(HOTLINE_TEST_HEADER),
        value: Value::HotlineParameters {
            fields: TEST_FIELDS,
        },
        wire: HOTLINE_TEST_FRAME,
        body_range: 20..30,
        fragment_frames: Some(HOTLINE_TEST_FRAMES),
    },
    Vector {
        name: "modbus-read-request-zero-transaction",
        protocol: Protocol::ModbusTcp,
        context: Context::Modbus {
            transaction_id: 0,
            unit_id: 0x11,
        },
        value: Value::ModbusReadRequest {
            function: 0x03,
            start_address: 0,
            quantity: 2,
        },
        wire: &[
            0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x11, 0x03, 0x00, 0x00, 0x00, 0x02,
        ],
        body_range: 7..12,
        fragment_frames: None,
    },
    Vector {
        name: "modbus-read-success-maximum-transaction",
        protocol: Protocol::ModbusTcp,
        context: Context::Modbus {
            transaction_id: u16::MAX,
            unit_id: 0x12,
        },
        value: Value::ModbusReadResponse {
            function: 0x03,
            registers: REGISTER_VALUES,
        },
        wire: &[
            0xff, 0xff, 0x00, 0x00, 0x00, 0x07, 0x12, 0x03, 0x04, 0x12, 0x34, 0x56, 0x78,
        ],
        body_range: 7..13,
        fragment_frames: None,
    },
    Vector {
        name: "modbus-read-exception",
        protocol: Protocol::ModbusTcp,
        context: Context::Modbus {
            transaction_id: 3,
            unit_id: 0x13,
        },
        value: Value::ModbusException {
            function: 0x83,
            exception_code: 0x02,
        },
        wire: &[0x00, 0x03, 0x00, 0x00, 0x00, 0x03, 0x13, 0x83, 0x02],
        body_range: 7..9,
        fragment_frames: None,
    },
];

/// An otherwise valid Hotline header with a non-Boolean reply marker.
pub(crate) const HOTLINE_BAD_REPLY_MARKER: [u8; 20] = {
    let mut bytes = [0; 20];
    bytes.copy_from_slice(VECTOR_CASES[0].wire);
    bytes[1] = 2;
    bytes
};
