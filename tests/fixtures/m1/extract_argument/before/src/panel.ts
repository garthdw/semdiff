export class Panel extends Component {
  constructor(owner: Component, id: string, widgetOptions: WidgetOptions) {
    super(owner, id);

    MenuBuilder.attachItems(widgetOptions);

    new KeyboardShortcutListeners(this, 'InteractionHandler', {
      options: new WidgetOptions({
        ...widgetOptions.props,
        widgetStyle: {
          ...widgetOptions.props.widgetStyle,
          columnSize: 1024,
          spacing: css.Distance.columns(5),
        },
      }),
      keyTable,
    });
  }
}
