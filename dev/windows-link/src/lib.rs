#![no_std]
#[macro_export]
macro_rules! link {
    ("advapi32.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "advapi32")] $($rest)*););
    ("bcrypt.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "bcrypt")] $($rest)*););
    ("crypt32.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "crypt32")] $($rest)*););
    ("iphlpapi.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "iphlpapi")] $($rest)*););
    ("kernel32.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "kernel32")] $($rest)*););
    ("ntdll.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "ntdll")] $($rest)*););
    ("ole32.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "ole32")] $($rest)*););
    ("oleaut32.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "oleaut32")] $($rest)*););
    ("secur32.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "secur32")] $($rest)*););
    ("shell32.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "shell32")] $($rest)*););
    ("user32.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "user32")] $($rest)*););
    ("userenv.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "userenv")] $($rest)*););
    ("winhttp.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "winhttp")] $($rest)*););
    ("ws2_32.dll" $($rest:tt)*) => ($crate::declare!(#[link(name = "ws2_32")] $($rest)*););
    ($other:literal $($rest:tt)*) => ($crate::declare!(#[doc = $other] $($rest)*););
}
#[doc(hidden)]
#[macro_export]
macro_rules! declare {
    (#[$library:meta] $abi:literal $($link_name:literal)? fn $name:ident($($params:tt)*) $(-> $ret:ty)?) => (
        #[$library]
        unsafe extern $abi {
            $(#[link_name=$link_name])?
            pub fn $name($($params)*) $(-> $ret)?;
        }
        #[allow(non_camel_case_types)]
        pub type $name = unsafe extern $abi fn($($params)*) $(-> $ret)?;
    )
}
