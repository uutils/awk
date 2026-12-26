// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::io;

use parser::MetaId;
use uucore::error::strip_errno;

use super::{Interpreter, Pending, Place, Result};
use crate::{
    InterpreterError,
    ir::{Arg, ArgTy, Reg},
    vm::{
        io::{InputSource, IoRequest, Scan, StreamKind},
        types::Value,
    },
};

impl Interpreter<'_> {
    pub(super) fn getline_redirected(
        &mut self,
        dest: Reg,
        place: Option<Place>,
        (name, ty): (Arg, ArgTy),
        kind: StreamKind,
        metadata: &[MetaId],
    ) -> Result<Option<IoRequest>> {
        let name = self.get_val(name, ty, metadata, Value::clone)?;
        let name = &*name.to_bytes();
        if name.is_empty() {
            let err = io::ErrorKind::InvalidInput.into();
            return Err(InterpreterError::Io(self.get_span(metadata), err));
        }
        let Some(id) = self.io.find(name, kind) else {
            if self.sandbox {
                let err = io::ErrorKind::PermissionDenied.into();
                return Err(InterpreterError::Io(self.get_span(metadata), err));
            }
            let id = self.io.open(name, kind);
            self.ctx.pending = Some(Pending::Open { id, dest });
            let source = InputSource::new(name, kind);
            return Ok(Some(IoRequest::Open { id, source }));
        };

        let input = &mut self.io.get_mut(id).input;
        let (var, rt) = match input.next_record(&self.separator, self.mode) {
            Ok(Scan::Record { record, rt }) => {
                let var = place.map(|place| (place, Value::new_input_string(record.into())));
                if var.is_none() {
                    self.record.write_new().extend_from_slice(record);
                }
                (var, rt)
            }
            Ok(Scan::End { skipped }) => {
                if skipped {
                    self.symbols.rt = Value::new_str(b"");
                }
                // BUG(gawk): a field target raises NF here, even though nothing is stored.
                self.write_reg(dest, Value::new_int(0));
                return Ok(None);
            }
            Ok(Scan::NeedMore) => {
                let buf = input.take();
                self.ctx.pending = Some(Pending::Read { id, dest });
                return Ok(Some(IoRequest::Read { id, buf }));
            }
            Err(e) => return Err(InterpreterError::Regex(self.get_span(metadata), e)),
        };
        self.symbols.rt = rt;
        if let Some((place, val)) = var {
            place.write(self, val, self.get_span(metadata))?;
        }
        self.write_reg(dest, Value::new_int(1));
        Ok(None)
    }

    pub(super) fn getline_failed(&mut self, dest: Reg, err: &io::Error) {
        self.symbols.errno = Value::new_string(strip_errno(err).as_bytes().into());
        self.write_reg(dest, Value::new_int(-1));
        self.ctx.program_counter += 1;
    }
}
