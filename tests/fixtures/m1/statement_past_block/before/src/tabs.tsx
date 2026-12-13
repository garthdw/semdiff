export function Tabs({ active }: Props) {
  const title = "Main page";
  return (
    <nav className="tabs tabs-top" aria-label="Main navigation">
      <a className="btn primary" href="/home">Home page</a>
      <p>Welcome back to the app.</p>
      <b title={title}>{active}</b>
    </nav>
  );
}
