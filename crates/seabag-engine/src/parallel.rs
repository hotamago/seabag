//! Work on several threads whose results are used in the order the work was given out.

use std::{io, thread::JoinHandle};

use crossbeam_channel::{Receiver, Sender};

type Work<T> = Box<dyn FnOnce() -> T + Send>;

pub struct Ordered<T, S> {
    work: Sender<(Work<T>, Sender<T>)>,
    order: Sender<Receiver<T>>,
    consumer: JoinHandle<io::Result<S>>,
}

impl<T: Send + 'static, S: Send + 'static> Ordered<T, S> {
    /// `consume` gets the results one after the other in a thread of its own, together with `state`.
    pub fn new(
        threads: usize,
        mut state: S,
        mut consume: impl FnMut(&mut S, T) -> io::Result<()> + Send + 'static,
    ) -> Ordered<T, S> {
        let (work, queue) = crossbeam_channel::bounded::<(Work<T>, Sender<T>)>(threads);
        let (order, results) = crossbeam_channel::bounded::<Receiver<T>>(threads * 4);
        for _ in 0..threads {
            let queue = queue.clone();
            std::thread::spawn(move || {
                for (work, result) in queue {
                    let _ = result.send(work());
                }
            });
        }
        let consumer = std::thread::spawn(move || {
            for result in results {
                let result = result.recv().map_err(|_| io::Error::other("a thread stopped unexpectedly"))?;
                consume(&mut state, result)?;
            }
            Ok(state)
        });
        Ordered { work, order, consumer }
    }

    /// Fails after an error of the consumer, which [`Self::finish`] returns.
    pub fn submit(&self, work: impl FnOnce() -> T + Send + 'static) -> io::Result<()> {
        let gone = || io::Error::from(io::ErrorKind::BrokenPipe);
        let (sender, receiver) = crossbeam_channel::bounded(1);
        self.order.send(receiver).map_err(|_| gone())?;
        self.work.send((Box::new(work), sender)).map_err(|_| gone())
    }

    /// Wait for everything and return the state. Use this also after an error of [`Self::submit`].
    pub fn finish(self) -> io::Result<S> {
        drop((self.work, self.order));
        self.consumer
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the writing thread stopped unexpectedly")))
    }
}
