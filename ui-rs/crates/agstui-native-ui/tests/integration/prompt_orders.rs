use super::*;

// Keep the original test paths for keys first. Exercise the same cases
// again with the lists already available.
macro_rules! cases {
    ($($name:ident => $run:ident($($arg:expr),*);)*) => {
        $(
            #[test]
            fn $name() {
                $run($($arg,)* Order::KeysFirst);
            }
        )*

        mod lists_first {
            use super::*;

            $(
                #[test]
                fn $name() {
                    $run($($arg,)* Order::ListsFirst);
                }
            )*
        }
    };
}
pub(super) use cases;

#[test]
fn enter_then_queue() {
    submit(
        Catalog::Queued,
        "last queued\n\x18\n",
        "last queued",
        Order::KeysFirst,
    );
}
#[test]
fn queue_then_enter() {
    submit(
        Catalog::Loaded,
        "last sent\x18\n\n",
        "last sent",
        Order::KeysFirst,
    );
}
