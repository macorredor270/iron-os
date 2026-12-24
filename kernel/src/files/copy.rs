//! `sendfile` and `copy_file_range`: copies between descriptors in the kernel.

use super::*;

/// Copies up to `length` bytes of the regular file `input`, from `from` or its
/// offset, to `output`. Only what was written moves the offsets.
fn transfer(
    process: &Process,
    user: &mut dyn UserSpace,
    input: &OpenFile,
    from: Option<u64>,
    output: &OpenFile,
    to: Option<u64>,
    length: u64,
) -> Result<u64, i64> {
    if !input.is_regular() {
        return Err(EINVAL);
    }
    let start = from.unwrap_or_else(|| *input.offset.lock());
    // The size now is the limit, so a file copied onto itself ends.
    let size = match &input.snapshot {
        Some(snapshot) => snapshot.len() as u64,
        None => with_fs(&process.cred, |fs| Ok(fs.stat(input.ino)?.size))?,
    };
    let length = length.min(size.saturating_sub(start));
    let mut done = 0;
    let mut failure = None;
    while done < length {
        let step = (length - done).min(MAX_TRANSFER as u64) as usize;
        let wrote = read_file(process, user, input, step, Some(start + done)).and_then(|data| {
            let at = to.map(|to| to + done);
            Ok((data.len(), write_file(process, user, output, &data, at)?))
        });
        match wrote {
            Ok((read, written)) => {
                done += written as u64;
                if read == 0 || written < read {
                    break;
                }
            }
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    if from.is_none() {
        *input.offset.lock() = start + done;
    }
    match failure {
        Some(error) if done == 0 => Err(error),
        _ => Ok(done),
    }
}

/// An `loff_t` argument: null means the offset of the descriptor.
fn read_offset(user: &mut dyn UserSpace, address: u64) -> Result<Option<u64>, i64> {
    if address == 0 {
        return Ok(None);
    }
    let mut raw = [0u8; 8];
    if !user.copy_from_user(address, &mut raw) {
        return Err(EFAULT);
    }
    let offset = i64::from_le_bytes(raw);
    u64::try_from(offset).map(Some).map_err(|_| EINVAL)
}

fn advance(
    user: &mut dyn UserSpace,
    address: u64,
    offset: Option<u64>,
    count: u64,
) -> Result<(), i64> {
    match offset {
        Some(offset) if !user.copy_to_user(address, &(offset + count).to_le_bytes()) => Err(EFAULT),
        _ => Ok(()),
    }
}

pub fn sendfile(
    process: &mut Process,
    user: &mut dyn UserSpace,
    output: u64,
    input: u64,
    offset_address: u64,
    length: u64,
) -> i64 {
    result((|| {
        let input = process.files.lock().get(input)?;
        let output = process.files.lock().get(output)?;
        let from = read_offset(user, offset_address)?;
        let count = transfer(process, user, &input, from, &output, None, length)?;
        advance(user, offset_address, from, count)?;
        Ok(count as i64)
    })())
}

/// `copy_file_range(in, &in_offset, out, &out_offset, length, flags)`.
pub fn copy_file_range(process: &mut Process, user: &mut dyn UserSpace, args: [u64; 6]) -> i64 {
    result((|| {
        let input = process.files.lock().get(args[0])?;
        let output = process.files.lock().get(args[2])?;
        if args[5] != 0 || !output.is_regular() {
            return Err(EINVAL);
        }
        let from = read_offset(user, args[1])?;
        let to = read_offset(user, args[3])?;
        let count = transfer(process, user, &input, from, &output, to, args[4])?;
        advance(user, args[1], from, count)?;
        advance(user, args[3], to, count)?;
        Ok(count as i64)
    })())
}
