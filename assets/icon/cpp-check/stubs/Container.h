#ifndef STUB_CONTAINER_H
#define STUB_CONTAINER_H
#include <vector>
#include <SupportDefs.h>
#include "IconBuild.h"
_BEGIN_ICON_NAMESPACE
template<class Type>
class Container {
public:
	bool AddItem(Type* item) { fItems.push_back(item); return true; }
	Type* ItemAt(int32 index) const
		{ return index >= 0 && index < (int32)fItems.size()
			? fItems[index] : 0; }
	int32 CountItems() const { return (int32)fItems.size(); }
	int32 IndexOf(const Type* item) const
	{
		for (size_t i = 0; i < fItems.size(); i++)
			if (fItems[i] == item)
				return (int32)i;
		return -1;
	}
private:
	std::vector<Type*> fItems;
};
_END_ICON_NAMESPACE
#endif
