export function Tabs({ active }: Props) {
  const title = "Main menu";
  return (
    <nav className="tabs tabs-bottom" aria-label="Main navigation">
      <a className="button primary" href="/home">Home</a>
      <p>Welcome back to the application.</p>
      <b title={title}>{active}</b>
    </nav>
  );
}
