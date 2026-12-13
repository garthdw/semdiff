const PENDING = 'pending';

type Chunk<T> = {
  status: string,
  value: T,
};

function resolve(chunk) {
  chunk.status = PENDING;
}
