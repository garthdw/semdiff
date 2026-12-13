export class Panel extends Component {
  constructor(owner: Component, id: string, widgetOptions: WidgetOptions) {
    super(owner, id);

    MenuBuilder.attachItems(widgetOptions);

    const panelOptions = new WidgetOptions({
      ...widgetOptions.props,
      widgetStyle: {
        ...widgetOptions.props.widgetStyle,
        columnSize: 1024,
        spacing: css.Distance.columns(5),
      },
    });

    new KeyboardShortcutListeners(this, 'InteractionHandler', {
      options: panelOptions,
      keyTable,
    });
  }
}
