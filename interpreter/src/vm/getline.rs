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

impl<'a> Interpreter<'a> {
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

        let mut val = place.map(|_| Value::new_untyped());
        let input = &mut self.io.get_mut(id).input;
        match input.next_record(&self.separator, self.mode) {
            Ok(Scan::Record { record, rt }) => {
                self.record.receive(record, val.as_mut());
                self.symbols.rt = rt;
                self.store_record(dest, place, val, metadata)?;
            }
            Ok(Scan::End { skipped }) => {
                if skipped {
                    self.symbols.rt = Value::new_str(b"");
                }
                // BUG(gawk): a field target raises NF here, even though nothing is stored.
                self.write_reg(dest, Value::new_int(0));
            }
            Ok(Scan::NeedMore) => {
                let buf = input.take();
                self.ctx.pending = Some(Pending::Read { id, dest });
                return Ok(Some(IoRequest::Read { id, buf }));
            }
            Err(e) => return Err(InterpreterError::Regex(self.get_span(metadata), e)),
        }
        Ok(None)
    }

    pub(super) fn getline_input(
        &mut self,
        dest: Reg,
        place: Option<Place>,
        metadata: &[MetaId],
    ) -> Result<Option<IoRequest>> {
        let mut val = place.map(|_| Value::new_untyped());
        match self.next_input_record(val.as_mut()) {
            Ok(true) => {
                self.store_record(dest, place, val, metadata)?;
                Ok(None)
            }
            Ok(false) => {
                self.ctx.pending = Some(Pending::Input { dest });
                Ok(Some(IoRequest::NextInput))
            }
            Err(e) => Err(InterpreterError::Regex(self.get_span(metadata), e)),
        }
    }

    fn store_record(
        &mut self,
        dest: Reg,
        place: Option<Place>,
        val: Option<Value<'a>>,
        metadata: &[MetaId],
    ) -> Result<()> {
        if let Some((place, val)) = place.zip(val) {
            place.write(self, val, self.get_span(metadata))?;
        }
        self.write_reg(dest, Value::new_int(1));
        Ok(())
    }

    pub(super) fn getline_failed(&mut self, dest: Reg, err: &io::Error) {
        self.symbols.errno = Value::new_string(strip_errno(err).as_bytes().into());
        self.write_reg(dest, Value::new_int(-1));
        self.ctx.program_counter += 1;
    }
}
