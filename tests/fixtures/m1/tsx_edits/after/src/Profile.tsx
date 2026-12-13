import React, { useEffect, useMemo, useState } from "react";
import { Avatar } from "./Avatar";
import { fetchUser } from "./api";

export function Profile({ size, id, onClose }: Props) {
  const [error, setError] = useState(null);
  const [user, setUser] = useState(null);
  const label = useMemo(() => user?.name, [user]);

  useEffect(() => {
    fetchUser(id).then(setUser).catch(setError);
  }, [id]);

  return (
    <section>
      <h1>Hello, {label}!</h1>
      <Avatar user={user} size={size} />
      <p>Welcome back to the application.</p>
      <button onClick={onClose}>Close</button>
    </section>
  );
}

export function Row({ a, b, c }: Props) {
  const { y, x } = a;
  return <tr><td>{y}</td><td>{x}</td></tr>;
}
