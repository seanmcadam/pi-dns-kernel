#[cfg(not(feature = "std"))]
use alloc::{string::String, vec::Vec};

#[derive(Debug, Clone, PartialEq)]
pub struct DnsPacket {
    pub header: Header,
    pub questions: Vec<Question>,
    pub answers: Vec<ResourceRecord>,
    pub authority: Vec<ResourceRecord>,
    pub additional: Vec<ResourceRecord>,
}

impl DnsPacket {
    pub fn new(id: u16) -> Self {
        Self {
            header: Header {
                id,
                qr: false,
                opcode: 0,
                aa: false,
                tc: false,
                rd: true,
                ra: false,
                z: 0,
                rcode: 0,
                qdcount: 0,
                ancount: 0,
                nscount: 0,
                arcount: 0,
            },
            questions: Vec::new(),
            answers: Vec::new(),
            authority: Vec::new(),
            additional: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub id: u16,
    pub qr: bool,
    pub opcode: u8,
    pub aa: bool,
    pub tc: bool,
    pub rd: bool,
    pub ra: bool,
    pub z: u8,
    pub rcode: u8,
    pub qdcount: u16,
    pub ancount: u16,
    pub nscount: u16,
    pub arcount: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub name: String,
    pub qtype: QueryType,
    pub qclass: QueryClass,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResourceRecord {
    pub name: String,
    pub rtype: RecordType,
    pub rclass: RecordClass,
    pub ttl: u32,
    pub rdata: RData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryType {
    A = 1,
    NS = 2,
    CNAME = 5,
    SOA = 6,
    PTR = 12,
    MX = 15,
    TXT = 16,
    AAAA = 28,
    ANY = 255,
}

impl QueryType {
    pub fn from_u16(value: u16) -> Option<Self> {
        match value {
            1 => Some(Self::A),
            2 => Some(Self::NS),
            5 => Some(Self::CNAME),
            6 => Some(Self::SOA),
            12 => Some(Self::PTR),
            15 => Some(Self::MX),
            16 => Some(Self::TXT),
            28 => Some(Self::AAAA),
            255 => Some(Self::ANY),
            _ => None,
        }
    }
}

pub type RecordType = QueryType;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryClass {
    IN = 1,
}

impl QueryClass {
    pub fn from_u16(value: u16) -> Option<Self> {
        match value {
            1 => Some(Self::IN),
            _ => None,
        }
    }
}

pub type RecordClass = QueryClass;

#[derive(Debug, Clone, PartialEq)]
pub enum RData {
    A([u8; 4]),
    AAAA([u8; 16]),
    CNAME(String),
    PTR(String),
    NS(String),
    MX { priority: u16, exchange: String },
    TXT(String),
    Unknown(Vec<u8>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_packet_defaults_are_a_recursive_query() {
        let packet = DnsPacket::new(0x1111);
        assert_eq!(packet.header.id, 0x1111);
        assert!(!packet.header.qr);
        assert_eq!(packet.header.opcode, 0);
        assert!(!packet.header.aa);
        assert!(!packet.header.tc);
        assert!(packet.header.rd);
        assert!(!packet.header.ra);
        assert_eq!(packet.header.z, 0);
        assert_eq!(packet.header.rcode, 0);
        assert_eq!(packet.header.qdcount, 0);
        assert_eq!(packet.header.ancount, 0);
        assert_eq!(packet.header.nscount, 0);
        assert_eq!(packet.header.arcount, 0);
        assert!(packet.questions.is_empty());
        assert!(packet.answers.is_empty());
        assert!(packet.authority.is_empty());
        assert!(packet.additional.is_empty());
    }

    #[test]
    fn query_type_from_u16_covers_every_known_value_and_rejects_others() {
        assert_eq!(QueryType::from_u16(1), Some(QueryType::A));
        assert_eq!(QueryType::from_u16(2), Some(QueryType::NS));
        assert_eq!(QueryType::from_u16(5), Some(QueryType::CNAME));
        assert_eq!(QueryType::from_u16(6), Some(QueryType::SOA));
        assert_eq!(QueryType::from_u16(12), Some(QueryType::PTR));
        assert_eq!(QueryType::from_u16(15), Some(QueryType::MX));
        assert_eq!(QueryType::from_u16(16), Some(QueryType::TXT));
        assert_eq!(QueryType::from_u16(28), Some(QueryType::AAAA));
        assert_eq!(QueryType::from_u16(255), Some(QueryType::ANY));
        assert_eq!(QueryType::from_u16(0), None);
        assert_eq!(QueryType::from_u16(41), None);
        assert_eq!(QueryType::from_u16(256), None);
        assert_eq!(RecordType::from_u16(1), Some(RecordType::A));
    }

    #[test]
    fn query_class_from_u16_accepts_in_only() {
        assert_eq!(QueryClass::from_u16(1), Some(QueryClass::IN));
        assert_eq!(QueryClass::from_u16(0), None);
        assert_eq!(QueryClass::from_u16(3), None);
        assert_eq!(QueryClass::from_u16(255), None);
        assert_eq!(RecordClass::from_u16(1), Some(RecordClass::IN));
    }
}
