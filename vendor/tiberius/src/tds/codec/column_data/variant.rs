//! `sql_variant` values carry their own type. See [MS-TDS] 2.2.5.5.4.
use std::{borrow::Cow, convert::TryFrom};

use byteorder::{ByteOrder, LittleEndian};
use uuid::Uuid;

use crate::{
    error::Error,
    numeric::Numeric,
    sql_read_bytes::SqlReadBytes,
    tds::{codec::guid, Collation},
    time::{Date, DateTime2, DateTimeOffset, Time},
    ColumnData, FixedLenType, VarLenType,
};

/// The longest value a variant can hold, with its type information.
const MAX_LEN: usize = 8016;

async fn bytes<R>(src: &mut R, len: usize) -> crate::Result<Vec<u8>>
where
    R: SqlReadBytes + Unpin,
{
    let mut data = Vec::with_capacity(len);
    for _ in 0..len {
        data.push(src.read_u8().await?);
    }
    Ok(data)
}

pub(crate) async fn decode<R>(src: &mut R) -> crate::Result<ColumnData<'static>>
where
    R: SqlReadBytes + Unpin,
{
    let invalid = || Error::Protocol("sql_variant: invalid value".into());
    let total = src.read_u32_le().await? as usize;
    if total == 0 {
        return Ok(ColumnData::String(None));
    }
    if !(2..=MAX_LEN).contains(&total) {
        return Err(invalid());
    }
    let base = src.read_u8().await?;
    let properties = src.read_u8().await? as usize;
    let len = total.checked_sub(2 + properties).ok_or_else(invalid)?;
    let properties = bytes(src, properties).await?;

    if let Ok(fixed) = FixedLenType::try_from(base) {
        return super::fixed_len::decode(src, &fixed).await;
    }
    let property = |index: usize| properties.get(index).copied().ok_or_else(invalid);
    let value = match VarLenType::try_from(base).map_err(|()| invalid())? {
        VarLenType::Guid => {
            let mut data = <[u8; 16]>::try_from(bytes(src, len).await?).map_err(|_| invalid())?;
            guid::reorder_bytes(&mut data);
            ColumnData::Guid(Some(Uuid::from_bytes(data)))
        }
        VarLenType::Daten => ColumnData::Date(Some(Date::decode(src).await?)),
        VarLenType::Timen => {
            let scale = property(0)? as usize;
            ColumnData::Time(Some(Time::decode(src, scale, len).await?))
        }
        VarLenType::Datetime2 => {
            let scale = property(0)? as usize;
            let time = len.saturating_sub(3);
            ColumnData::DateTime2(Some(DateTime2::decode(src, scale, time).await?))
        }
        VarLenType::DatetimeOffsetn => {
            let scale = property(0)? as usize;
            let time = u8::try_from(len.saturating_sub(5)).map_err(|_| invalid())?;
            ColumnData::DateTimeOffset(Some(DateTimeOffset::decode(src, scale, time).await?))
        }
        VarLenType::Decimaln | VarLenType::Numericn => {
            let len = u8::try_from(len).map_err(|_| invalid())?;
            ColumnData::Numeric(Numeric::decode_sized(src, len, property(1)?).await?)
        }
        VarLenType::BigVarBin | VarLenType::BigBinary => {
            ColumnData::Binary(Some(Cow::Owned(bytes(src, len).await?)))
        }
        VarLenType::BigVarChar | VarLenType::BigChar => {
            if properties.len() < 5 {
                return Err(invalid());
            }
            let collation = Collation::new(LittleEndian::read_u32(&properties), property(4)?);
            let text = collation
                .encoding()?
                .decode_without_bom_handling_and_without_replacement(&bytes(src, len).await?)
                .ok_or_else(|| Error::Encoding("invalid sequence".into()))?
                .into_owned();
            ColumnData::String(Some(Cow::Owned(text)))
        }
        VarLenType::NVarchar | VarLenType::NChar => {
            let data = bytes(src, len).await?;
            let units: Vec<_> = data.chunks_exact(2).map(LittleEndian::read_u16).collect();
            ColumnData::String(Some(Cow::Owned(String::from_utf16(&units)?)))
        }
        _ => return Err(invalid()),
    };
    Ok(value)
}
