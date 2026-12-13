import React, { useState, useEffect, useMemo } from "react";
import { fetchUser } from "./api";
import { Avatar } from "./Avatar";

export function Profile({ id, onClose, size }: Props) {
  const [user, setUser] = useState(null);
  const [error, setError] = useState(null);
  const label = useMemo(() => user?.name, [user]);

  useEffect(() => {
    fetchUser(id).then(setUser).catch(setError);
  }, [id]);

  return (
    <section>
      <Avatar user={user} size={size} />
      <h1>Hello, {label}</h1>
      <p>Welcome back to the app.</p>
      <button onClick={onClose}>Close</button>
    </section>
  );
}

export function Row({ a, b, c }: Props) {
  const { x, y } = a;
  return <tr><td>{x}</td><td>{y}</td></tr>;
}
