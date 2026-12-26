export class Panel extends Component {
  constructor(owner: Component, id: string, widgetOptions: WidgetOptions) {
    super(owner, id);

    MenuBuilder.attachItems(widgetOptions);
  }
}
