use crate::{error::Error, numeric::Numeric, sql_read_bytes::SqlReadBytes, ColumnData};

/// Money is a scaled integer. A float cannot hold every value.
pub(crate) async fn decode<R>(src: &mut R, len: u8) -> crate::Result<ColumnData<'static>>
where
    R: SqlReadBytes + Unpin,
{
    let value = match len {
        0 => None,
        4 => Some(src.read_i32_le().await? as i128),
        8 => {
            let high = src.read_i32_le().await? as i128;
            let low = src.read_u32_le().await? as i128;
            Some((high << 32) | low)
        }
        _ => {
            return Err(Error::Protocol(
                format!("money: length of {} is invalid", len).into(),
            ))
        }
    };

    Ok(ColumnData::Numeric(
        value.map(|value| Numeric::new_with_scale(value, 4)),
    ))
}
