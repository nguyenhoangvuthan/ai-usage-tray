use super::Action;
use std::sync::mpsc::Sender;
#[derive(Clone)]
pub struct Tray {
    pub provider: String,
    pub title: String,
    pub tooltip: String,
    pub icons: Vec<ksni::Icon>,
    pub sender: Sender<Action>,
}
impl ksni::Tray for Tray {
    fn id(&self) -> String {
        format!("ai-usage-tray-{}", self.provider)
    }
    fn title(&self) -> String {
        self.title.clone()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icons.clone()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: self.title.clone(),
            description: self.tooltip.clone(),
            ..Default::default()
        }
    }
    fn activate(&mut self, _: i32, _: i32) {
        let _ = self.sender.send(Action::Show);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        [
            ("Mở bảng usage", Action::Show),
            ("Làm mới", Action::Refresh),
            ("Cấu hình hiển thị…", Action::Settings),
            ("Thử thông báo reset", Action::TestAlarm),
            ("Thoát", Action::Quit),
        ]
        .into_iter()
        .map(|(label, action)| {
            ksni::menu::StandardItem {
                label: label.into(),
                activate: Box::new(move |tray: &mut Self| {
                    if matches!(action, Action::Quit) {
                        eprintln!("Thoát: chọn từ menu khay {}", tray.provider);
                    }
                    let _ = tray.sender.send(action);
                }),
                ..Default::default()
            }
            .into()
        })
        .collect()
    }
}
