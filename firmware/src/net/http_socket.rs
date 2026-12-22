//! picoserve on embassy-net's xarxa sockets. picoserve 0.21 has this for embassy-net 0.9
//! on smoltcp; drop it when a release supports xarxa (sammhicks/picoserve#124).

use embassy_futures::select::{Either, select};
use embassy_net::tcp::{Error, TcpReader, TcpSocket, TcpWriter};
use embassy_time::Duration;
use picoserve::Timer;
use picoserve::io::{ReadExt as _, Socket, Write};
use picoserve::mem::{BorrowedBuffer, BorrowedCursor};

pub struct Runtime;

pub struct EmbassyTimer;

impl Timer<Runtime> for EmbassyTimer {
    async fn delay(&self, duration: picoserve::time::Duration) {
        embassy_time::Timer::after(Duration::from_millis(duration.as_millis())).await;
    }
}

pub struct Writer<'a, 'd>(TcpWriter<'a, 'd>);

impl embedded_io_async::ErrorType for Writer<'_, '_> {
    type Error = Error;
}

impl embedded_io_async::Write for Writer<'_, '_> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        self.0.write(buf).await
    }

    async fn flush(&mut self) -> Result<(), Error> {
        self.0.flush().await
    }
}

impl Write for Writer<'_, '_> {
    async fn write_with<F: FnOnce(BorrowedCursor<'_>) -> R, R>(&mut self, f: F) -> Result<R, Error> {
        let mut out = None;
        self.0
            .write_with(|buf| {
                let mut buffer = BorrowedBuffer::new(buf);
                out = Some(f(buffer.unfilled()));
                buffer.len()
            })
            .await?;
        // `write_with` calls the closure exactly once before it returns `Ok`.
        Ok(out.expect("closure ran"))
    }
}

pub struct HttpSocket<'a>(pub TcpSocket<'a, 'static>);

impl Socket<Runtime> for HttpSocket<'_> {
    type Error = Error;
    type ReadHalf<'b>
        = TcpReader<'b, 'static>
    where
        Self: 'b;
    type WriteHalf<'b>
        = Writer<'b, 'static>
    where
        Self: 'b;

    fn split(&mut self) -> (Self::ReadHalf<'_>, Self::WriteHalf<'_>) {
        let (r, w) = self.0.split();
        (r, Writer(w))
    }

    async fn abort<T: Timer<Runtime>>(
        mut self,
        timeouts: &picoserve::Timeouts,
        timer: &T,
    ) -> Result<(), picoserve::Error<Error>> {
        self.0.abort();
        // Dropping the socket now would lose the RST.
        flush(&mut self.0, timeouts, timer).await
    }

    async fn shutdown<T: Timer<Runtime>>(
        mut self,
        timeouts: &picoserve::Timeouts,
        timer: &T,
    ) -> Result<(), picoserve::Error<Error>> {
        self.0.close();
        // Read until the client closes too: dropping a socket with unread data resets the
        // connection, and the client may lose the end of the response.
        let (mut rx, mut tx) = self.0.split();
        let drained = select(
            timer.run_with_timeout(timeouts.read_request, rx.discard_all_data()),
            async {
                match tx.flush().await {
                    Ok(()) => core::future::pending().await,
                    Err(e) => e,
                }
            },
        )
        .await;
        match drained {
            Either::First(r) => {
                r.map_err(picoserve::Error::ReadTimeout)?
                    .map_err(picoserve::Error::Read)?;
            }
            Either::Second(e) => return Err(picoserve::Error::Write(e)),
        }
        flush(&mut self.0, timeouts, timer).await
    }
}

async fn flush<T: Timer<Runtime>>(
    socket: &mut TcpSocket<'_, 'static>,
    timeouts: &picoserve::Timeouts,
    timer: &T,
) -> Result<(), picoserve::Error<Error>> {
    timer
        .run_with_timeout(timeouts.write, socket.flush())
        .await
        .map_err(picoserve::Error::WriteTimeout)?
        .map_err(picoserve::Error::Write)
}
