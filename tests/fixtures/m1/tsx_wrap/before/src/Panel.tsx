import React from "react";

export function Panel({ items, user, open }: Props) {
  return (
    <div className="panel">
      <h2>{user.name}</h2>
      <ul>
        {items.map((item) => (
          <li key={item.id}>{item.label}</li>
        ))}
      </ul>
      <Footer open={open} />
    </div>
  );
}

export function Banner({ error }: Props) {
  return (
    <div className="banner">
      <Icon name="warn" />
      <p>{error}</p>
    </div>
  );
}

export function Toolbar({ canEdit }: Props) {
  return (
    <nav>
      <Edit />
      <Share />
    </nav>
  );
}
