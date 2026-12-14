//! Bidirectional, lossless projections between owned rows and domain inputs.
macro_rules! row_view {
    ($stored:ident, $view:ty, copy { $($copy:ident),* }, clone { $($clone:ident),* }, convert { $($convert:ident),* }) => {
        impl From<&crate::model::$stored> for $view {
            fn from(v: &crate::model::$stored) -> Self {
                Self { $($copy: v.$copy,)* $($clone: v.$clone.clone(),)* $($convert: (&v.$convert).into(),)* }
            }
        }
        impl From<crate::model::$stored> for $view {
            fn from(v: crate::model::$stored) -> Self { (&v).into() }
        }
        impl From<&$view> for crate::model::$stored {
            fn from(v: &$view) -> Self {
                Self { $($copy: v.$copy,)* $($clone: v.$clone.clone(),)* $($convert: (&v.$convert).into(),)* }
            }
        }
        impl From<$view> for crate::model::$stored {
            fn from(v: $view) -> Self { (&v).into() }
        }
    };
}
