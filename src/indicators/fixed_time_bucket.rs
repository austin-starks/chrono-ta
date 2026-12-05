use chrono::{DateTime, Utc};
use std::time::Duration;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BucketUpdate {
    First,
    Replace,
    Append,
}

#[cfg(feature = "serde")]
#[derive(Deserialize)]
#[serde(rename = "FixedTimeBucket")]
struct RawFixedTimeBucket {
    width: Duration,
    current: Option<[i64; 2]>,
}

#[cfg(feature = "serde")]
impl TryFrom<RawFixedTimeBucket> for FixedTimeBucket {
    type Error = &'static str;

    fn try_from(raw: RawFixedTimeBucket) -> std::result::Result<Self, Self::Error> {
        if raw.width.is_zero() {
            return Err("FixedTimeBucket width must be non-zero");
        }
        Ok(Self {
            width: raw.width,
            current: raw.current,
        })
    }
}

/// Tracks fixed-width UTC buckets for indicators whose window does not imply a
/// sampling cadence, such as true range and crossovers.
#[cfg_attr(
    feature = "serde",
    derive(Serialize, Deserialize),
    serde(try_from = "RawFixedTimeBucket")
)]
#[derive(Debug, Clone)]
pub(crate) struct FixedTimeBucket {
    width: Duration,
    // Low and high words preserve the complete signed bucket index in codecs
    // such as BSON that only support signed integers up to 64 bits.
    current: Option<[i64; 2]>,
}

impl FixedTimeBucket {
    pub(crate) fn new(width: Duration) -> crate::errors::Result<Self> {
        if width.is_zero() {
            return Err(crate::errors::TaError::InvalidParameter);
        }
        Ok(Self {
            width,
            current: None,
        })
    }

    pub(crate) fn update(&mut self, timestamp: DateTime<Utc>) -> BucketUpdate {
        let width_nanos = super::duration_nanos(self.width);
        let ts_nanos = super::timestamp_nanos(timestamp);
        let index = ts_nanos.div_euclid(width_nanos);
        let bucket = [index as i64, (index >> 64) as i64];

        let update = match self.current {
            None => BucketUpdate::First,
            Some(current) if current == bucket => BucketUpdate::Replace,
            Some(_) => BucketUpdate::Append,
        };
        self.current = Some(bucket);
        update
    }

    pub(crate) fn reset(&mut self) {
        self.current = None;
    }

    pub(crate) fn width(&self) -> Duration {
        self.width
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn handles_out_of_order_timestamps_without_panicking() {
        let mut buckets = FixedTimeBucket::new(Duration::from_secs(60)).unwrap();
        let t1 = Utc.with_ymd_and_hms(2026, 1, 1, 10, 2, 0).unwrap();
        let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 10, 1, 0).unwrap();
        assert_eq!(buckets.update(t1), BucketUpdate::First);
        assert_eq!(buckets.update(t0), BucketUpdate::Append);
        assert_eq!(
            buckets.update(t0 + chrono::Duration::seconds(30)),
            BucketUpdate::Replace
        );
    }

    #[test]
    fn handles_nanosecond_buckets_beyond_i64_range() {
        let mut buckets = FixedTimeBucket::new(Duration::from_nanos(1)).unwrap();
        let t_far_1 = Utc.with_ymd_and_hms(2500, 1, 1, 0, 0, 0).unwrap();
        let t_far_2 = t_far_1 + chrono::Duration::nanoseconds(1);
        assert_eq!(buckets.update(t_far_1), BucketUpdate::First);
        assert_eq!(buckets.update(t_far_1), BucketUpdate::Replace);
        assert_eq!(buckets.update(t_far_2), BucketUpdate::Append);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn restores_wide_bucket_ids_from_3_0_3_bincode_snapshots() {
        #[derive(Serialize)]
        struct PreviousBucket {
            width: Duration,
            current: Option<i128>,
        }
        for year in [1400, 2026, 2500] {
            let time = Utc.with_ymd_and_hms(year, 1, 1, 0, 0, 0).unwrap();
            let old = PreviousBucket {
                width: Duration::from_nanos(1),
                current: Some(crate::indicators::timestamp_nanos(time)),
            };
            let bytes = bincode::serialize(&old).unwrap();
            let mut restored: FixedTimeBucket = bincode::deserialize(&bytes).unwrap();
            assert_eq!(restored.update(time), BucketUpdate::Replace);
            assert_eq!(bincode::serialize(&restored).unwrap(), bytes);
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn deserialize_rejects_zero_width_in_bincode_and_map_formats() {
        use serde::de::value::{Error as ValueError, MapDeserializer};
        use serde::de::IntoDeserializer;

        #[derive(Serialize)]
        struct ZeroWidthBucket {
            width: Duration,
            current: Option<[i64; 2]>,
        }

        // Bincode (positional wire format)
        let bytes = bincode::serialize(&ZeroWidthBucket {
            width: Duration::ZERO,
            current: None,
        })
        .unwrap();
        let err = bincode::deserialize::<FixedTimeBucket>(&bytes).unwrap_err();
        assert!(
            err.to_string().contains("non-zero"),
            "unexpected error: {err}"
        );

        // Map-based deserializer (JSON / BSON wire format: struct keyed by field names)
        #[derive(Clone)]
        enum FieldVal {
            Dur(Duration),
            Cur(Option<[i64; 2]>),
        }

        impl<'de> IntoDeserializer<'de, ValueError> for FieldVal {
            type Deserializer = FieldValDeserializer;
            fn into_deserializer(self) -> Self::Deserializer {
                FieldValDeserializer(self)
            }
        }

        struct FieldValDeserializer(FieldVal);

        impl<'de> serde::Deserializer<'de> for FieldValDeserializer {
            type Error = ValueError;

            fn deserialize_any<V: serde::de::Visitor<'de>>(
                self,
                visitor: V,
            ) -> std::result::Result<V::Value, Self::Error> {
                match self.0 {
                    FieldVal::Dur(d) => {
                        let entries = [
                            ("secs", d.as_secs()),
                            ("nanos", u64::from(d.subsec_nanos())),
                        ];
                        MapDeserializer::new(entries.into_iter()).deserialize_any(visitor)
                    }
                    FieldVal::Cur(None) => visitor.visit_none(),
                    FieldVal::Cur(Some(words)) => {
                        let seq = serde::de::value::SeqDeserializer::new(words.into_iter());
                        visitor.visit_some(seq)
                    }
                }
            }

            serde::forward_to_deserialize_any! {
                bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
                bytes byte_buf option unit unit_struct newtype_struct seq tuple
                tuple_struct map struct enum identifier ignored_any
            }
        }

        let zero_map = MapDeserializer::<_, ValueError>::new(
            [
                ("width", FieldVal::Dur(Duration::ZERO)),
                ("current", FieldVal::Cur(None)),
            ]
            .into_iter(),
        );
        let map_err = FixedTimeBucket::deserialize(zero_map).unwrap_err();
        assert!(
            map_err.to_string().contains("non-zero"),
            "unexpected map error: {map_err}"
        );

        let valid_map = MapDeserializer::<_, ValueError>::new(
            [
                ("width", FieldVal::Dur(Duration::from_secs(60))),
                ("current", FieldVal::Cur(Some([42, 0]))),
            ]
            .into_iter(),
        );
        let valid = FixedTimeBucket::deserialize(valid_map).unwrap();
        assert_eq!(valid.width(), Duration::from_secs(60));
    }
}
