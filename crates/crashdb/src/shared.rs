use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::db::{Database, DbError, Transaction};
use crate::disk::DiskFile;

enum Turn {
    Lead,
    Done(Result<u64, DbError>),
}

#[derive(Debug)]
struct Waiting {
    transaction: Transaction,
    turn: Sender<Turn>,
}

impl std::fmt::Debug for Turn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lead => f.write_str("Lead"),
            Self::Done(answer) => f.debug_tuple("Done").field(answer).finish(),
        }
    }
}

#[derive(Debug, Default)]
struct Queue {
    waiting: Vec<Waiting>,
    has_leader: bool,
}

#[derive(Debug)]
pub struct SharedDatabase<F> {
    database: Mutex<Database<F>>,
    queue: Mutex<Queue>,
}

impl<F: DiskFile> SharedDatabase<F> {
    pub fn new(database: Database<F>) -> Self {
        Self {
            database: Mutex::new(database),
            queue: Mutex::new(Queue::default()),
        }
    }

    pub fn commit(&self, transaction: Transaction) -> Result<u64, DbError> {
        let (turn, turns) = mpsc::channel();
        {
            let mut queue = self.queue();
            if !queue.has_leader {
                queue.has_leader = true;
                turn.send(Turn::Lead).map_err(|_closed| leader_lost())?;
            }
            queue.waiting.push(Waiting { transaction, turn });
        }
        self.wait(&turns)
    }

    fn wait(&self, turns: &Receiver<Turn>) -> Result<u64, DbError> {
        loop {
            match turns.recv() {
                Ok(Turn::Lead) => self.commit_waiting(),
                Ok(Turn::Done(answer)) => return answer,
                Err(_closed) => return Err(leader_lost()),
            }
        }
    }

    fn commit_waiting(&self) {
        let _handover = Handover(&self.queue);
        let (transactions, turns): (Vec<_>, Vec<_>) = std::mem::take(&mut self.queue().waiting)
            .into_iter()
            .map(|waiting| (waiting.transaction, waiting.turn))
            .unzip();
        let answers = match self.database.lock() {
            Ok(mut database) => database.commit_group(&transactions),
            Err(_poisoned) => transactions
                .iter()
                .map(|_| Err(DbError::ReadOnly))
                .collect(),
        };
        for (turn, answer) in turns.into_iter().zip(answers) {
            drop(turn.send(Turn::Done(answer)));
        }
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        self.database
            .lock()
            .map_err(|_poisoned| DbError::ReadOnly)?
            .get(key)
    }

    pub fn database_mut(&mut self) -> Result<&mut Database<F>, DbError> {
        self.database
            .get_mut()
            .map_err(|_poisoned| DbError::ReadOnly)
    }

    pub fn into_inner(self) -> Result<Database<F>, DbError> {
        self.database
            .into_inner()
            .map_err(|_poisoned| DbError::ReadOnly)
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        lock_queue(&self.queue)
    }
}

fn lock_queue(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Handover<'a>(&'a Mutex<Queue>);

impl Drop for Handover<'_> {
    fn drop(&mut self) {
        let mut queue = lock_queue(self.0);
        queue.has_leader = queue
            .waiting
            .first()
            .is_some_and(|next| next.turn.send(Turn::Lead).is_ok());
    }
}

fn leader_lost() -> DbError {
    DbError::CommitUnknown(io::Error::other("the group leader stopped unexpectedly"))
}
