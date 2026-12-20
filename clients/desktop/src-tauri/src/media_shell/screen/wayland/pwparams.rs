//! PipeWire SPA parameter encoding.
//!
//! These objects describe what the capture side can read. They are separated from the
//! stream lifecycle because their pod construction is dense but independent.

use std::io::Cursor;

use pipewire as pw;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::VideoFormat;
use pw::spa::param::ParamType;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{self, ChoiceValue, Property, Value};
use pw::spa::sys;
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Rectangle, SpaTypes};

use super::pw::MAX_CAPTURE_FPS;

fn serialize_object(obj: pod::Object, what: &str) -> Result<Vec<u8>, String> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
        .map(|success| success.0.into_inner())
        .map_err(|e| format!("serialize the PipeWire {what}: {e}"))
}

/// Restrict buffer memory to types CPU code may read. Without this a compositor may
/// hand over a DMA-BUF; its bytes can be GPU-tiled rather than an image in memory.
pub(super) fn buffers_param() -> Result<Vec<u8>, String> {
    let memptr = 1i32 << sys::SPA_DATA_MemPtr;
    let memfd = 1i32 << sys::SPA_DATA_MemFd;
    let cpu_types = memptr | memfd;
    let obj = pod::Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            Property::new(
                sys::SPA_PARAM_BUFFERS_buffers as u32,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: 3,
                        min: 2,
                        max: 16,
                    },
                ))),
            ),
            Property::new(sys::SPA_PARAM_BUFFERS_blocks as u32, Value::Int(1)),
            Property::new(sys::SPA_PARAM_BUFFERS_align as u32, Value::Int(16)),
            Property {
                key: sys::SPA_PARAM_BUFFERS_dataType as u32,
                flags: pod::PropertyFlags::empty(),
                value: Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Flags {
                        default: cpu_types,
                        flags: Vec::new(),
                    },
                ))),
            },
        ],
    };
    serialize_object(obj, "buffer parameters")
}

/// The raw 32-bit layouts Sona can convert. BGRA first because KWin uses that layout
/// for shared-memory screen capture; the compositor's own offer decides the final one.
pub(super) fn enum_format_param(
    default_width: u32,
    default_height: u32,
) -> Result<Vec<u8>, String> {
    use pw::spa::pod::{object, property};
    let obj = object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        property!(FormatProperties::MediaType, Id, MediaType::Video),
        property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRA,
            VideoFormat::BGRx,
            VideoFormat::ARGB,
            VideoFormat::xRGB,
            VideoFormat::ABGR,
            VideoFormat::xBGR,
            VideoFormat::RGBA,
            VideoFormat::RGBx,
        ),
        property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: default_width,
                height: default_height
            },
            Rectangle {
                width: 1,
                height: 1
            },
            Rectangle {
                width: 10000,
                height: 10000
            }
        ),
        property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction {
                num: MAX_CAPTURE_FPS,
                denom: 1
            },
            Fraction { num: 0, denom: 1 },
            Fraction {
                num: 1000,
                denom: 1
            }
        ),
        property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            Fraction {
                num: MAX_CAPTURE_FPS,
                denom: 1
            },
            Fraction { num: 1, denom: 1 },
            Fraction {
                num: MAX_CAPTURE_FPS,
                denom: 1
            }
        ),
    );
    serialize_object(obj, "format parameters")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pipewire::spa::pod::deserialize::PodDeserializer;
    use pipewire::spa::utils::{ChoiceEnum, Id};

    fn format_object() -> pod::Object {
        let bytes = enum_format_param(640, 480).expect("encode the format offer");
        let (rest, value) =
            PodDeserializer::deserialize_any_from(&bytes).expect("the encoded format offer parses");
        assert!(rest.is_empty());
        let Value::Object(object) = value else {
            panic!("the format offer is not an object")
        };
        object
    }

    fn property<'a>(object: &'a pod::Object, key: FormatProperties) -> &'a Value {
        &object
            .properties
            .iter()
            .find(|property| property.key == key.as_raw())
            .unwrap_or_else(|| panic!("missing format property {key:?}"))
            .value
    }

    fn int_range(value: &Value) -> (i32, i32, i32) {
        let Value::Choice(ChoiceValue::Int(Choice(_, ChoiceEnum::Range { default, min, max }))) =
            value
        else {
            panic!("not an integer range: {value:?}")
        };
        (*default, *min, *max)
    }

    fn uint_property(object: &pod::Object, key: u32) -> &Value {
        &object
            .properties
            .iter()
            .find(|property| property.key == key)
            .unwrap_or_else(|| panic!("missing buffer property {key}"))
            .value
    }

    fn fraction_range(value: &Value) -> (Fraction, Fraction, Fraction) {
        let Value::Choice(ChoiceValue::Fraction(Choice(
            _,
            ChoiceEnum::Range { default, min, max },
        ))) = value
        else {
            panic!("not a fraction range: {value:?}")
        };
        (*default, *min, *max)
    }

    #[test]
    fn the_buffer_offer_allows_producer_layout_and_cpu_memory() {
        let bytes = buffers_param().expect("encode the buffer offer");
        let (rest, value) =
            PodDeserializer::deserialize_any_from(&bytes).expect("the encoded buffer offer parses");
        assert!(rest.is_empty());
        let Value::Object(object) = value else {
            panic!("the buffer offer is not an object")
        };
        assert_eq!(object.id, ParamType::Buffers.as_raw());
        assert_eq!(
            int_range(uint_property(
                &object,
                sys::SPA_PARAM_BUFFERS_buffers as u32
            )),
            (3, 2, 16)
        );
        assert_eq!(
            uint_property(&object, sys::SPA_PARAM_BUFFERS_blocks as u32),
            &Value::Int(1)
        );
        assert!(
            object.properties.iter().all(|property| property.key
                != sys::SPA_PARAM_BUFFERS_size as u32
                && property.key != sys::SPA_PARAM_BUFFERS_stride as u32),
            "the producer must remain free to pad rows"
        );
        let Value::Choice(ChoiceValue::Int(Choice(_, ChoiceEnum::Flags { default, .. }))) =
            uint_property(&object, sys::SPA_PARAM_BUFFERS_dataType as u32)
        else {
            panic!("buffer memory types are not flags")
        };
        let memptr = 1i32 << sys::SPA_DATA_MemPtr;
        let memfd = 1i32 << sys::SPA_DATA_MemFd;
        let dmabuf = 1i32 << sys::SPA_DATA_DmaBuf;
        assert_eq!(*default & (memptr | memfd), memptr | memfd);
        assert_eq!(*default & dmabuf, 0);
    }

    #[test]
    fn the_format_offer_accepts_fixed_rates_and_caps_variable_ones() {
        let object = format_object();
        assert_eq!(object.id, ParamType::EnumFormat.as_raw());
        assert_eq!(
            property(&object, FormatProperties::MediaType),
            &Value::Id(Id(MediaType::Video.as_raw()))
        );
        assert_eq!(
            property(&object, FormatProperties::MediaSubtype),
            &Value::Id(Id(MediaSubtype::Raw.as_raw()))
        );

        let (default, min, max) =
            fraction_range(property(&object, FormatProperties::VideoFramerate));
        assert_eq!((default.num, default.denom), (MAX_CAPTURE_FPS, 1));
        assert_eq!((min.num, min.denom), (0, 1));
        assert_eq!((max.num, max.denom), (1000, 1));

        let (default, min, max) =
            fraction_range(property(&object, FormatProperties::VideoMaxFramerate));
        assert_eq!((default.num, default.denom), (MAX_CAPTURE_FPS, 1));
        assert_eq!((min.num, min.denom), (1, 1));
        assert_eq!((max.num, max.denom), (MAX_CAPTURE_FPS, 1));
    }
}
