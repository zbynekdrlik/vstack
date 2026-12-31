// The calls into the library of Spout (vendor/spout2, SpoutDX 2.007.017), one step each. What to
// do about what they say is decided in Rust (src/state.rs), where it is tested on every system.
//
// No exception leaves this file. The codes are those of src/state.rs.

// The headers of the library are not ours, so their warnings are not either.
#pragma warning(push, 0)
#include "SpoutDX.h"
#pragma warning(pop)

#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <new>
#include <set>
#include <string>

namespace {

constexpr int kDone = 0;
constexpr int kRenamed = 1;
constexpr int kLeftOut = 2;
constexpr int kFailed = 3;
constexpr int kException = 4;
constexpr int kNotCopied = 6;

// SendTexture of the library copies the picture, flushes and announces it at once. The flush only
// hands the work to the card, so a receiver could take a picture that is half old and half new.
// This does the same steps, but announces the picture when the card has done the copy, and lets
// nobody in before. It also mends what CheckSender leaves undone when the size changes.
class WholePictures : public spoutDX {
   public:
    int Send(ID3D11Texture2D* texture, ID3D11Query* copied, unsigned long long limit_ms) {
        D3D11_TEXTURE2D_DESC desc = {};
        texture->GetDesc(&desc);
        const DWORD format = static_cast<DWORD>(desc.Format);
        const bool is_other = IsInitialized() && (desc.Width != m_Width || desc.Height != m_Height ||
                                                  format != m_dwFormat);
        if (is_other) {
            LetGo();
        }
        if (!OpenDirectX11() || !CheckSender(desc.Width, desc.Height, format) ||
            (is_other && !IsTold())) {
            return kFailed;
        }
        // Somebody has had the picture for 67 ms. The library leaves the new one out and says nothing.
        if (!frame.CheckTextureAccess(m_pSharedTexture)) {
            return kLeftOut;
        }
        m_pImmediateContext->CopyResource(m_pSharedTexture, texture);
        m_pImmediateContext->End(copied);
        m_pImmediateContext->Flush();
        const int result = Wait(copied, limit_ms);
        if (result == kDone) {
            frame.SetNewFrame();
        }
        frame.AllowTextureAccess(m_pSharedTexture);
        return result;
    }

   private:
    // CheckSender does this for a picture of another size, but through its member `spoutdx`, which has
    // no device when the application gave one: nothing is released then, and each change of the size
    // would leave a texture on the card.
    void LetGo() {
        if (m_pSharedTexture) {
            m_pSharedTexture->Release();
            m_pSharedTexture = nullptr;
            m_pImmediateContext->Flush();
        }
    }

    // Whether the entry of the sender has the new texture. CheckSender does not say so when somebody
    // had the lock of the entry, and the receivers would go on with the old one.
    bool IsTold() {
        if (HasEntryOfThis()) {
            return true;
        }
        sendernames.UpdateSender(m_SenderName, m_Width, m_Height, m_dxShareHandle, m_dwFormat);
        return HasEntryOfThis();
    }

    bool HasEntryOfThis() {
        unsigned int width = 0;
        unsigned int height = 0;
        HANDLE handle = nullptr;
        DWORD format = 0;
        return sendernames.GetSenderInfo(m_SenderName, width, height, handle, format) &&
               width == m_Width && height == m_Height && format == m_dwFormat &&
               HandleToLong(handle) == HandleToLong(m_dxShareHandle);
    }

    int Wait(ID3D11Query* copied, unsigned long long limit_ms) {
        const unsigned long long start = GetTickCount64();
        for (;;) {
            BOOL is_done = FALSE;
            const HRESULT hr = m_pImmediateContext->GetData(
                copied, &is_done, static_cast<UINT>(sizeof(is_done)), 0);
            if (hr == S_OK && is_done) {
                return kDone;
            }
            if (FAILED(hr) || GetTickCount64() - start > limit_ms) {
                return kNotCopied;
            }
            SwitchToThread();
        }
    }
};

// The library can show a message in a window (SpoutMessageBox), with a function of Windows that only
// programs with a manifest for Common Controls 6 have: every other one does not even start
// (0xC0000139). Nothing here shows a message, and a sender must never stop for one.
HRESULT WINAPI NoWindow(const TASKDIALOGCONFIG*, int* button, int*, BOOL*) {
    if (button) {
        *button = 0;
    }
    return E_NOTIMPL;
}

// The runtime ends the whole program when a copy of a text has no room for it (strncpy_s). The
// library copies names out of memory that every program can write, so one name without an end would
// do that. While this lives the copy fails instead: it gives an empty text, where the library stops.
class NoSuddenEnd {
   public:
    NoSuddenEnd() : before_(_set_thread_local_invalid_parameter_handler(&GoOn)) {}
    ~NoSuddenEnd() { _set_thread_local_invalid_parameter_handler(before_); }
    NoSuddenEnd(const NoSuddenEnd&) = delete;
    NoSuddenEnd& operator=(const NoSuddenEnd&) = delete;

   private:
    static void __cdecl GoOn(const wchar_t*, const wchar_t*, const wchar_t*, unsigned int,
                             uintptr_t) {}
    _invalid_parameter_handler before_;
};

struct Sender {
    WholePictures dx;
    // The name that was asked for. Spout may give another one.
    std::string name;
};

}  // namespace

extern "C" {

// The place where the library looks for the address of that function. It is here before the linker
// asks Windows for it.
extern decltype(&TaskDialogIndirect) __imp_TaskDialogIndirect;
decltype(&TaskDialogIndirect) __imp_TaskDialogIndirect = &NoWindow;

// A sender on `device`, which has to live longer than it: the library does not count itself among
// the users of the device. First the senders of dead programs leave the list. NULL after an
// exception.
Sender* spout_out_open(ID3D11Device* device, const char* name) {
    const NoSuddenEnd guard;
    Sender* sender = nullptr;
    try {
        sender = new Sender();
        sender->name = name;
        sender->dx.OpenDirectX11(device);
        sender->dx.sendernames.CleanSenders();
        return sender;
    } catch (...) {
        delete sender;
        return nullptr;
    }
}

// Whether the list has the name: 1 yes, 0 no, -1 it cannot be read.
int spout_out_listed(Sender* sender) {
    const NoSuddenEnd guard;
    try {
        std::set<std::string> names;
        if (!sender->dx.sendernames.GetSenderNames(&names)) {
            return -1;
        }
        return names.count(sender->name) > 0 ? 1 : 0;
    } catch (...) {
        return -1;
    }
}

int spout_out_take_name(Sender* sender) {
    const NoSuddenEnd guard;
    try {
        sender->dx.SetSenderName(sender->name.c_str());
        return sender->name == sender->dx.GetName() ? kDone : kRenamed;
    } catch (...) {
        return kException;
    }
}

// The first picture enters the sender into the list.
int spout_out_send(Sender* sender, ID3D11Texture2D* texture, ID3D11Query* copied,
                   unsigned long long limit_ms) {
    const NoSuddenEnd guard;
    try {
        return sender->dx.Send(texture, copied, limit_ms);
    } catch (...) {
        return kException;
    }
}

// Whether the library has a sender now, and whether it has the name that was asked for.
void spout_out_facts(Sender* sender, bool* made, bool* same_name) {
    *made = sender->dx.IsInitialized();
    *same_name = std::strcmp(sender->dx.GetName(), sender->name.c_str()) == 0;
}

// Puts the name back into the list, with the same entry and the same picture.
int spout_out_list_again(Sender* sender) {
    const NoSuddenEnd guard;
    try {
        // It writes into the name only when it may give another one.
        char* name = sender->name.data();
        return sender->dx.sendernames.RegisterSenderName(name, false) ? kDone : kFailed;
    } catch (...) {
        return kException;
    }
}

// Takes back all that this sender entered, also half of it. FindSender looks only among the
// entries of this object, so nobody else's is touched.
int spout_out_give_up(Sender* sender) {
    const NoSuddenEnd guard;
    try {
        // With a number when Spout gave it one.
        const std::string name = sender->dx.GetName();
        sender->dx.ReleaseSender();
        if (!name.empty() && sender->dx.sendernames.FindSender(name.c_str())) {
            sender->dx.sendernames.ReleaseSenderName(name.c_str());
        }
        return kDone;
    } catch (...) {
        return kException;
    }
}

// The end of the sender: it leaves the list.
void spout_out_close(Sender* sender) {
    const NoSuddenEnd guard;
    delete sender;
}

}  // extern "C"
