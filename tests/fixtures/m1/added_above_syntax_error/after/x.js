const PENDING = 'pending';
const RESOLVED = 'resolved';
const REJECTED = 'rejected';

type Chunk<T> = {
  status: string,
  value: T,
};

function resolve(chunk) {
  chunk.status = PENDING;
}
