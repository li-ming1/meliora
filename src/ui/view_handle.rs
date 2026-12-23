use gpui::{AnyView, Entity, Render};

pub(crate) fn entity_view<V: Render>(entity: Entity<V>) -> AnyView {
    entity.into()
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext, Context, IntoElement, Render, TestAppContext, Window};

    struct TestView;

    impl Render for TestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::div()
        }
    }

    #[gpui::test]
    fn erased_view_preserves_its_entity_id_and_downcast(cx: &mut TestAppContext) {
        let (entity_id, erased) = cx.update(|cx| {
            let entity = cx.new(|_| TestView);
            let entity_id = entity.entity_id();
            (entity_id, super::entity_view(entity))
        });

        assert_eq!(erased.entity_id(), entity_id);
        assert_eq!(
            erased.downcast::<TestView>().unwrap().entity_id(),
            entity_id
        );
    }
}
